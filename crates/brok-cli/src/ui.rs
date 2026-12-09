//! Terminal output helpers. Colors follow `NO_COLOR` / TTY detection.
//!
//! Much of what brok prints was written by someone else: a shard, a skill, a
//! repository. Every message helper here escapes what a terminal would act on,
//! so do not pass them styled text. Whatever prints such text with `println!`
//! or puts it in a prompt goes through [`printable`], [`printable_block`] or
//! [`printable_json`].

use std::time::Duration;

use brok_core::verify::visible;
use console::style;
use indicatif::{ProgressBar, ProgressStyle};

/// Prints an error to stderr.
pub fn error(message: &str) {
    eprintln!("{} {}", style("error:").red().bold(), printable_block(message));
}

/// Prints a warning to stderr.
pub fn warn(message: &str) {
    eprintln!("{} {}", style("warning:").yellow().bold(), printable_block(message));
}

/// Prints a success line.
pub fn success(message: &str) {
    println!("{} {}", style("✓").green().bold(), printable_block(message));
}

/// Prints an informational step.
pub fn step(message: &str) {
    println!("{} {}", style("•").cyan(), printable_block(message));
}

/// Like [`step`], on stderr: for side notes that are not the command's
/// output (stdout may be piped or parsed as JSON).
pub fn note(message: &str) {
    eprintln!("{} {}", style("•").cyan(), printable_block(message));
}

/// Prints a dimmed hint.
pub fn hint(message: &str) {
    println!("  {}", style(printable_block(message)).dim());
}

/// Section header.
pub fn header(title: &str) {
    println!("{}", style(printable_block(title)).bold().underlined());
}

/// Longer runs of spaces are cut: they push what follows them onto a line of
/// its own, where it could pass for one of brok's.
const MAX_SPACES: usize = 8;

/// `text` on one line, for text someone else wrote: line breaks become spaces
/// and anything that could repaint, hide or reorder what the terminal shows is
/// written as an escape (`\u{1b}`).
pub fn printable(text: &str) -> String {
    let mut spaces = 0;
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        let c = if matches!(c, '\n' | '\r' | '\t') { ' ' } else { c };
        spaces = if c == ' ' || (c.is_whitespace() && !c.is_control()) { spaces + 1 } else { 0 };
        if spaces <= MAX_SPACES {
            out.push_str(&shown(c));
        }
    }
    out
}

/// Like [`printable`], keeping line breaks and tabs, for text meant to span
/// lines. A carriage return on its own is escaped: it would overwrite a line.
pub fn printable_block(text: &str) -> String {
    text.replace("\r\n", "\n")
        .chars()
        .map(|c| if matches!(c, '\n' | '\t') { c.to_string() } else { shown(c) })
        .collect()
}

/// An answer that arrives in pieces, written to the terminal as
/// [`printable_block`] would write it whole: a model chooses its text, and what
/// it says may come from the files it was given. A line break split between two
/// pieces stays one.
#[derive(Debug, Default)]
pub struct Answer {
    held: bool,
}

impl Answer {
    /// The next piece as the terminal may get it.
    pub fn show(&mut self, piece: &str) -> String {
        let mut text = if std::mem::take(&mut self.held) { format!("\r{piece}") } else { piece.to_owned() };
        if text.ends_with('\r') {
            text.pop();
            self.held = true;
        }
        printable_block(&text)
    }

    /// What is left when the answer ends: a carriage return that was waiting.
    pub fn end(&mut self) -> String {
        if std::mem::take(&mut self.held) { printable_block("\r") } else { String::new() }
    }
}

/// JSON as `serde_json` writes it, with what a terminal would act on written
/// as `\uXXXX`: the same values for a program, safe to read on screen.
pub fn printable_json(json: &str) -> String {
    let mut out = String::with_capacity(json.len());
    for c in json.chars() {
        // `serde_json` escapes line breaks in values: these are its layout.
        if c == '\n' || shown(c).starts_with(c) {
            out.push(c);
        } else {
            for unit in c.encode_utf16(&mut [0; 2]) {
                out.push_str(&format!("\\u{unit:04x}"));
            }
        }
    }
    out
}

/// One character as the terminal may get it. The joiners stay: emoji and
/// several scripts need them, and they move nothing.
fn shown(c: char) -> String {
    if matches!(c, '\u{200c}' | '\u{200d}') { c.to_string() } else { visible(c.encode_utf8(&mut [0; 4])) }
}

/// Prints the result of the static checks of `what`.
pub fn validation(what: &str, report: &brok_skills::check::Report) {
    println!("Checked {} (nothing was run):", printable(what));
    for check in &report.checks {
        let mark = if check.ok { style("✓").green() } else { style("✗").red() };
        println!("  {mark} {}: {}", check.id, printable(&check.detail));
        if let Some(next) = &check.next_step {
            hint(&format!("  next: {}", printable(next)));
        }
    }
}

/// Whether stdin and stdout are interactive terminals.
pub fn interactive() -> bool {
    console::user_attended() && console::Term::stdout().is_term()
}

/// A spinner for work of unknown length.
pub fn spinner(message: impl Into<String>) -> ProgressBar {
    let bar = ProgressBar::new_spinner();
    bar.set_style(ProgressStyle::with_template("{spinner:.cyan} {msg}").expect("valid template"));
    bar.set_message(printable(&message.into()));
    bar.enable_steady_tick(Duration::from_millis(100));
    bar
}

/// A progress bar counting items.
pub fn counter(total: u64, message: impl Into<String>) -> ProgressBar {
    let bar = ProgressBar::new(total);
    bar.set_style(
        ProgressStyle::with_template("{msg:>12} [{bar:30.cyan/blue}] {pos}/{len} ({eta})")
            .expect("valid template")
            .progress_chars("=> "),
    );
    bar.set_message(message.into());
    bar
}

/// A progress bar counting bytes.
pub fn bytes(total: Option<u64>, message: impl Into<String>) -> ProgressBar {
    let bar = ProgressBar::new(total.unwrap_or(0));
    bar.set_style(
        ProgressStyle::with_template("{msg:>24} [{bar:30.cyan/blue}] {bytes}/{total_bytes} {bytes_per_sec}")
            .expect("valid template")
            .progress_chars("=> "),
    );
    bar.set_message(message.into());
    bar
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_in_pieces_is_shown_like_a_whole_one() {
        let whole = "one\r\ntwo \u{1b}[2J\u{202e}three\r";
        for cut in 0..=whole.len() {
            if !whole.is_char_boundary(cut) {
                continue;
            }
            let mut answer = Answer::default();
            let shown = answer.show(&whole[..cut]) + &answer.show(&whole[cut..]) + &answer.end();
            assert_eq!(shown, printable_block(whole), "cut at {cut}");
            assert!(!shown.contains('\u{1b}') && !shown.contains('\u{202e}'));
        }
    }

    /// Escape, 8-bit CSI, OSC, bell, backspace, DEL, a lone carriage return,
    /// bidi overrides and isolates, the Arabic letter mark and tag characters.
    const HOSTILE: &str = "a\u{1b}[2Kb\u{9b}1Ac\u{1b}]0;t\u{7}d\u{8}e\u{7f}f\rg\u{202e}h\u{2066}i\u{61c}j\u{e0041}k";

    fn harmless(text: &str) -> bool {
        !text.chars().any(|c| {
            (c.is_control() && c != '\n' && c != '\t')
                || matches!(c, '\u{61c}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{e0000}'..='\u{e007f}')
        })
    }

    #[test]
    fn nothing_a_terminal_acts_on_gets_through() {
        for shown in [printable(HOSTILE), printable_block(HOSTILE), printable_json(HOSTILE)] {
            assert!(harmless(&shown), "{shown:?}");
        }
        assert!(printable(HOSTILE).starts_with("a\\u{1b}[2Kb\\u{9b}1Ac"), "{}", printable(HOSTILE));
        assert_eq!(printable("one\ntwo\r\nthree\tfour"), "one two  three four");
        assert_eq!(printable_block("one\r\n\ttwo\rthree"), "one\n\ttwo\\u{d}three");
        // Alignment survives, padding that would wrap does not.
        assert_eq!(printable("will run:        x"), "will run:        x");
        assert_eq!(printable(&format!("a{}b", " \u{3000}\n".repeat(100))).chars().count(), 10);
        // Ordinary text in any script, emoji included, is untouched.
        let ordinary = "Revisão: ünï, 中文, עברית, می\u{200c}خوام, 👩\u{200d}💻 ✓";
        assert_eq!(printable(ordinary), ordinary);
    }

    #[test]
    fn json_keeps_its_values() {
        let value = serde_json::json!({ "d": HOSTILE, "list": ["\u{202e}"] });
        let shown = printable_json(&serde_json::to_string_pretty(&value).unwrap());
        assert!(harmless(&shown), "{shown:?}");
        assert_eq!(serde_json::from_str::<serde_json::Value>(&shown).unwrap(), value);
    }
}
