# Report of /work

Keep it short. Validation, rule findings and AI review stay in separate
sections: they are different kinds of evidence.

```markdown
## Done
<the outcome in one or two lines; say here if any criterion is not met>

## Acceptance criteria
1. met: <criterion>. Evidence: <test name, command and its output, or `path:line`>
2. not met: <criterion>. <why, and what is missing>

## Changes
- `path/to/file`: what changed (one line each)
- Tests added or changed: `path/to/test` (behaviour they cover)

## Validation (deterministic, `brok verify`)
Result: passed | partial | failed | incomplete | not run
- <step>: passed | failed | skipped | unavailable | not run
Checks run outside `brok verify`, if any: <command>: <result>

## Review
- Rule findings (`brok review --report`): <count by severity, or none>
- AI review (`code-review` skill): <verdict>; open findings, most severe first,
  at `path:line`. These are judgement, not proof.

## Risks and remaining work
- <risk, debt or deferred item, with where it is>
- Not checked: <what you did not run or could not verify>
```

List every acceptance criterion of step 3, in order and with its number, none
left out: each is `met` or `not met`, nothing in between. `met` needs evidence
you saw; without it the criterion is `not met`.

A step you did not run says "not run" and why. Never round "partial" up to
"passed".
