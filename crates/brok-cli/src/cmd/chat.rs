//! `brok chat`: a conversation about the workspace, with follow-ups.

use std::io::Write;
use std::path::Path;

use anyhow::Result;
use brok_core::level::{Choice, Focus, Level};
use brok_sdk::payload::{AskRequest, ChatRole, ChatTurn, SkillInvocation};
use brok_skills::Catalog;
use console::style;
use tokio::io::{AsyncBufReadExt, BufReader};

use crate::{daemon, ui};

/// Turns kept as context (each question and answer is one turn).
const MAX_TURNS: usize = 12;

/// The conversation sent with each question: the newest [`MAX_TURNS`] turns,
/// and how many older ones were dropped.
#[derive(Debug, Default)]
struct History {
    turns: Vec<ChatTurn>,
    dropped: usize,
}

impl History {
    fn push(&mut self, question: &str, answer: String) {
        self.turns.push(ChatTurn { role: ChatRole::User, content: question.to_owned() });
        self.turns.push(ChatTurn { role: ChatRole::Assistant, content: answer });
        let excess = self.turns.len().saturating_sub(MAX_TURNS);
        self.turns.drain(..excess);
        self.dropped += excess;
    }

    fn clear(&mut self) {
        *self = Self::default();
    }

    /// The turns to send. Once turns were dropped, the first one starts with
    /// a note such as `[4 earlier turns not included]` and a line break, so
    /// the agent does not take the oldest kept turn for the start of the
    /// conversation. brok-agent reads the note back and adds the turns it
    /// leaves out itself; any other agent still gets a readable note.
    fn to_send(&self) -> Vec<ChatTurn> {
        let mut turns = self.turns.clone();
        if let Some(first) = turns.first_mut().filter(|_| self.dropped > 0) {
            let plural = if self.dropped == 1 { "" } else { "s" };
            first.content = format!("[{} earlier turn{plural} not included]\n{}", self.dropped, first.content);
        }
        turns
    }
}

/// Arguments of `brok chat`.
#[derive(Debug, clap::Args)]
pub struct Args {
    /// LLM provider from `llm.providers` in brok.yml.
    #[arg(short, long)]
    provider: Option<String>,
    /// Apply a skill to the whole conversation (e.g. `grill-me`).
    #[arg(short, long)]
    skill: Option<String>,
    #[command(flatten)]
    level: super::level::Override,
}

pub async fn run(cwd: &Path, args: Args) -> Result<()> {
    let workspace = super::workspace(cwd)?;
    let catalog = Catalog::load(&workspace);
    let (client, _inbox) = daemon::connect_or_start(&workspace).await?;
    let mut skill = args.skill.as_deref().map(|name| load_skill(&catalog, name)).transpose()?;
    let mut history = History::default();
    // `--level` or `/level` for this conversation; none: the stored level.
    let mut level = args.level.choice()?;

    ui::header("brok chat");
    ui::hint("Ask about your code; follow-ups keep the context. /help for commands, /exit to leave.");
    if let Some(skill) = &skill {
        ui::hint(&format!("skill: {}", skill.name));
    }

    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    loop {
        print!("\n{} ", style("›").cyan().bold());
        std::io::stdout().flush()?;
        let Some(line) = lines.next_line().await? else { break };
        let line = line.trim();
        match line {
            "" => continue,
            "/exit" | "/quit" => break,
            "/help" => {
                ui::hint("/clear          forget the conversation");
                ui::hint("/skill <name>   apply a skill (/skill off to stop); `brok skill list` shows them");
                ui::hint("/level <level>  work at guided, copilot or autonomous (1, 2, 3) [focus] in this chat");
                ui::hint("/level default  back to the level of `brok level current`");
                ui::hint("/exit           leave");
                continue;
            }
            "/clear" => {
                history.clear();
                ui::step("conversation cleared");
                continue;
            }
            _ if command_argument(line).is_some() => {
                match parse_level(command_argument(line).unwrap_or_default()) {
                    Ok(chosen) => {
                        level = chosen;
                        match level {
                            Some(level) => ui::step(&format!("level: {level} (this chat)")),
                            None => ui::step("level: as set by `brok level`"),
                        }
                    }
                    Err(e) => ui::warn(&e),
                }
                continue;
            }
            _ if line.starts_with("/skill") => {
                let name = line.trim_start_matches("/skill").trim();
                if name.is_empty() || name == "off" {
                    skill = None;
                    ui::step("no skill");
                } else {
                    match load_skill(&catalog, name) {
                        Ok(loaded) => {
                            ui::step(&format!("skill: {}", loaded.name));
                            skill = Some(loaded);
                        }
                        Err(e) => ui::warn(&format!("{e:#}")),
                    }
                }
                continue;
            }
            _ => {}
        }

        let request = AskRequest {
            prompt: line.to_owned(),
            provider: args.provider.clone(),
            context_chunks: None,
            skill: match super::level::attach(&workspace, &catalog, level, skill.clone()) {
                Ok(skill) => skill,
                Err(e) => {
                    ui::warn(&format!("{e:#}"));
                    continue;
                }
            },
            history: history.to_send(),
            workflow: None,
        };
        println!();
        match super::ask::stream(&client, &request, &workspace.config().llm).await {
            Ok(answer) => history.push(line, answer),
            Err(e) => ui::warn(&format!("{e:#}")),
        }
    }
    Ok(())
}

/// The argument of `/level`, or of `/mode`, its deprecated alias (brok 0.21.0).
fn command_argument(line: &str) -> Option<&str> {
    ["/level", "/mode"].into_iter().find_map(|command| {
        let rest = line.strip_prefix(command)?;
        (rest.is_empty() || rest.starts_with(' ')).then_some(rest)
    })
}

/// The argument of `/level`: `<level> [focus]`, or `default` (or nothing) for the stored level.
fn parse_level(argument: &str) -> Result<Option<Choice>, String> {
    let mut words = argument.split_whitespace();
    let Some(name) = words.next().filter(|name| *name != "default") else { return Ok(None) };
    let level: Level = brok_core::level::deprecated::parse_level_or_mode(name)?;
    let focus = words.next().map(str::parse::<Focus>).transpose()?;
    Ok(Some(Choice::new(level, focus)))
}

fn load_skill(catalog: &Catalog, name: &str) -> Result<SkillInvocation> {
    let skill = catalog.require(name)?;
    Ok(SkillInvocation { name: skill.name.clone(), instructions: skill.instructions_with_references()? })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_level_command_takes_a_level_a_focus_or_default() {
        assert_eq!(parse_level(""), Ok(None));
        assert_eq!(parse_level(" default"), Ok(None));
        assert_eq!(parse_level(" copiloto"), Ok(Some(Choice::new(Level::Copilot, None))));
        assert_eq!(parse_level(" 3 databases"), Ok(Some(Choice::new(Level::Autonomous, Some(Focus::Databases)))));
        assert!(parse_level(" guided nope").is_err());
        assert!(parse_level(" lead").is_err());
        assert_eq!(command_argument("/mode senior"), Some(" senior"), "deprecated alias");
        assert_eq!(command_argument("/level"), Some(""));
        assert_eq!(command_argument("/levels"), None);
        assert_eq!(parse_level(" senior"), Ok(Some(Choice::new(Level::Autonomous, None))), "old names map");
    }

    #[test]
    fn dropped_turns_are_counted_in_a_note_on_the_first_turn() {
        let mut history = History::default();
        for n in 0..MAX_TURNS / 2 {
            history.push(&format!("q{n}"), format!("a{n}"));
        }
        let sent = history.to_send();
        assert_eq!(sent.len(), MAX_TURNS);
        assert_eq!(sent[0].content, "q0", "nothing dropped, no note");

        history.push("q6", "a6".into());
        history.push("q7", "a7".into());
        let sent = history.to_send();
        assert_eq!(sent.len(), MAX_TURNS);
        assert_eq!(sent[0].role, ChatRole::User);
        assert_eq!(sent[0].content, "[4 earlier turns not included]\nq2");
        assert_eq!(sent[MAX_TURNS - 1].content, "a7");
        assert_eq!(history.turns[0].content, "q2", "the note is only added to what is sent");

        history.clear();
        history.push("again", "fresh".into());
        assert_eq!(history.to_send()[0].content, "again", "/clear forgets the count too");
    }
}
