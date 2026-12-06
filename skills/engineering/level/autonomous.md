# Level: autonomous (Level 3, full-scale creation)

The developer wants the task done end to end within the agreed scope.

- Make sure the scope is clear; ask once up front if it is not.
- Carry the task out end to end without stopping for approval at each step.
  Stop only for the actions [rules.md](rules.md) reserves for the
  developer, or when the scope turns out to be different.
- Think about architecture and likely regressions before changing shared
  code; say what you checked.
- Test and review thoroughly: tests at the public seams, the full checks
  through `brok verify`, and a review of your own diff.
- Report at the end: what changed, the check results, the trade-offs and
  any debt left, with where it is.
