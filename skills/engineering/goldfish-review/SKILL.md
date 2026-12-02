---
name: goldfish-review
description: Review a design document or spec against the live code with a reader who has none of the earlier conversation, so unstated assumptions show up as questions.
disable-model-invocation: true
---

# Goldfish review

A document written in a long session reads fine to its author, because the
author remembers what it leaves out. A goldfish remembers nothing. This skill
reviews a document the way a new teammate would: only from what is written
and what the code shows.

## Start clean

The review must not see the drafting conversation. Otherwise it fills the
gaps from memory and the gaps stay hidden.

- In a coding agent that can start a fresh session or sub-agent, do that, and
  give it only: the path of the document, the question below and the rules.
- Otherwise tell the person to open a new session and run this skill there. A
  review in the same session is not a goldfish review: say so, and stop.
- On a local model, `brok skill run goldfish-review "<path to the document>"`
  starts without history.

## Read

1. The document, once, top to bottom. Write down every question it makes you
   ask before you look at anything else.
2. For each claim about the code (a file, function, flag, behavior, number),
   check it with `brok search` or by opening the file. Do not trust the text.
3. Only then read the context the document links to, one file at a time.

## Report

```markdown
## Could not follow
Places where the text assumes something it does not say. Quote the line.

## Disagrees with the code
| Document says (line) | Code shows (path:line) | Consequence |

## Cannot be built as written
Steps that need a decision, an input or an order nobody gave.

## Checked and matching
One line each.
```

## Rules

- Quote or cite for every finding. A feeling without a line is not a finding.
- "Not found" is not "does not exist": say what you searched.
- Do not fix the document, and do not guess what the author meant. If you
  catch yourself filling a gap, that gap is the finding.
- Plain words. No praise and no apologies.
- The person decides what to change. Offer `/grill-me` for the open questions.
