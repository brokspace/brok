# Report of /work

Keep it short. Validation, rule findings and AI review stay in separate
sections: they are different kinds of evidence.

```markdown
## Done
<the outcome in one or two lines>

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

A step you did not run says "not run" and why. Never round "partial" up to
"passed".
