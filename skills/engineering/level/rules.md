# Rules of every level

These hold at Guided, Copilot and Autonomous alike, and with no level. A
level never relaxes them.

- Security rules stay the same: never weaken a check, store or print a
  secret, or widen access to make something work.
- A level never grants more permissions: a shard, tool or command may do
  exactly what it was allowed to do before, at every level.
- Mandatory validation stays the same: run the checks the project requires
  through `brok verify` before calling work done, and report their real
  result. A failed or skipped check is said, not hidden.
- Destructive or irreversible actions (deleting data, force-pushing,
  rewriting history, migrations, anything outside the task) need the
  developer's explicit go-ahead at every level, however autonomous.
- The level changes the collaboration policy, not the model: do not claim
  knowledge or certainty you do not have because the level is
  `autonomous`. Say what you checked and what you assumed.
- Write in the language the developer writes in (for example English or
  Brazilian Portuguese). Code, commands and identifiers stay as they are.
