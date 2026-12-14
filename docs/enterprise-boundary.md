# The enterprise boundary: public contracts for private modules

Organization features (single sign-on and provisioning, organization policy, a private registry or mirror, audit export,
air-gapped deployments) are built outside this repository, in modules that depend on what brok **publishes**, never on
its internals. The decision is [ADR 0013](adr/0013-open-core-and-repository-boundaries.md); this page lists the contracts,
how they change, and what stays private. No enterprise code is here: this is the surface such code can rely on.

## What stays private

Enterprise control plane, SSO/SAML/OIDC/SCIM, policy management, internal operations and support tools, anti-abuse
heuristics (never the only basis of a public badge), customer-private shards. Secrets, tokens, signing keys and personal
data are never committed anywhere.

## The contracts

A module may rely on these and on nothing else. "Reader rule" is what a module must do so that additive changes do not
break it.

| Contract | Where it is defined | Version marker | Reader rule |
|---|---|---|---|
| `shard.json` | `shard.schema.json` of [brok-sdk](https://github.com/brokspace/brok-sdk), [shards.md](shards.md#shardjson) | the SDK's semver | the manifest is strict: unknown keys are errors for brok, so a module writes only keys the schema has |
| `shards.lock` | [shards.md](shards.md#brokspace-hub), [ADR 0033](adr/0033-shard-hub-client-and-lock-version-2.md), [ADR 0012](adr/0012-shard-manifest-and-lockfile-compatibility.md) | top-level `version` (1, or 2 while a `hub` record exists) | refuse a `version` you do not know; ignore fields you do not know |
| `brok.yml` | [brok.schema.json](brok.schema.json), [configuration.md](configuration.md) | none (keys are added, never repurposed) | ignore keys you do not know |
| Hub HTTP API | the Hub's OpenAPI document; the client's calls are in ADR 0033 | `/api/v1` in the path | ignore fields you do not know; a private registry or mirror speaks this API and is selected with `--hub`, `BROK_HUB_URL` or `hub.url`; it authenticates with `Authorization: Bearer` access tokens (`bhub_...`, scopes `read`, `publish`) from `BROK_HUB_TOKEN` or `brok hub login` ([ADR 0040](adr/0040-hub-access-tokens-in-the-keyring.md)) |
| `hub-policy` ruleset and verdicts | [brok-shard-check](https://github.com/brokspace/brok-shard-check) `rulesets/hub-policy.json`, `docs/hub-policy.md` | ruleset `id` and `version` | an organization policy may be **stricter** (deny more); brok applies the stricter of its own and the Hub's verdict ([ADR 0034](adr/0034-local-verification-of-hub-attestations.md)) |
| Checker report, SBOM and signed predicate | brok-shard-check report schemas, CycloneDX, `https://brokspace.org/shard-check/v1` | `schemaVersion` in the report, the predicate URL | ignore fields you do not know; the predicate URL changes with a breaking change |
| Attestations | Sigstore bundles verified by `--attestation` and `--trusted-root` | the bundle's media type | a private Sigstore instance is supported by pinning its `trusted_root.json` |
| PR review report | [report.schema.json](pr-intelligence/report.schema.json), [baseline.schema.json](pr-intelligence/baseline.schema.json) | `version` in the document | as above |
| `brok shard install --consent-stdio` | [shards.md](shards.md#one-click-install-the-editor-protocol---consent-stdio), [ADR 0041](adr/0041-one-click-install-deep-link-and-editor-consent.md); golden events in `crates/brok-cli/tests/fixtures/consent-stdio/` | `schema` of the `start` event (1) | a client ignores unknown events and fields; additions inside a schema are additive and a breaking change bumps `schema`; a client treats an unknown error `code` as `failed`; exit code 2 (no events) means the flag is unknown or misused, so the client must upgrade brok |
| `--json` outputs | `brok usage --json` (`schema: 1`), `brok shard verify --json`, `brok shard search --json` | `schema` where present | read the fields documented for the command, ignore others |
| Local metrics and activity files | `metrics/*.jsonl`, `audit/shards.jsonl` ([shards.md](shards.md#activity-log-debugging), [troubleshooting.md](troubleshooting.md)) | none; one JSON object per line with `kind` | skip lines and fields you do not know; names and numbers only, never payloads |
| Event bus and topics | [ADR 0003](adr/0003-local-event-bus-with-capability-acls.md), the SDK | the SDK's semver | topics are capabilities declared in `shard.json` |
| MCP server | [ADR 0006](adr/0006-mcp-stdio-server-for-coding-agents.md) | MCP protocol version | tools are added, not renamed |

## Extension points in the code today

- **Consent.** `brok_shard::Consent` decides whether the capabilities of a shard are approved; the CLI's prompt, `--yes`
  and `--consent-stdio` (which asks a calling program, see the contract above) are three implementations. An
  organization policy is another (for example one that approves only listed permissions). `approve` receives the manifest
  and the report shown to the user; `decide` receives the same facts as data (verdict, evidence, digests, publisher,
  what an update widens) and answers the extra approvals too.
- **A registry of your own.** Point `--hub` or `BROK_HUB_URL` at a service that implements the Hub API. Artifacts are
  always verified by digest, and with `--require-attestation` against the trust root you pin, so a mirror cannot make an
  artifact trusted.
- **A stricter policy.** Run brok-shard-check with your own ruleset in CI, or wrap `brok shard install` and read the
  `local_verdict` and `attestation` records in `shards.lock`.
- **Audit export.** Read the files above; nothing needs brok's code. The activity log is off unless `debug.shard_log` is
  on, and is not tamper-evident.

There is deliberately no plugin loading inside the brok process: a module is a separate program that talks to brok
through the command line, the files and the bus.

## Versioning and deprecation (proposed; accepted when ADR 0036 is merged)

1. **Additive changes** (new optional fields, new keys, new commands, new `--json` fields) can ship in any release. A
   reader that follows the "reader rule" column is not affected.
2. **Breaking changes** (removing or renaming a field, changing its meaning, tightening what is accepted) need a new
   version marker (a new `schema`, lock `version`, ruleset version or `/api/vN` path). The old one keeps being produced or
   accepted for **at least two minor releases and 90 days**, whichever is longer, unless it is a security problem.
3. A deprecation is announced in the `Deprecated` section of the CHANGELOG with the release that removes it, and by a
   warning where brok can give one. brok refuses a version it does not know and never silently drops the records of a
   newer one (as lock version 2 does today).
4. A change an enterprise module needs is made in the public repository first, with a test that a consumer of the old
   contract still works. `crates/brok-cli/tests/enterprise_contract.rs` is such a consumer: it uses only the binary and
   the documented outputs and imports nothing from brok's crates.
5. Until brok is 1.0, "stable" means this policy, not a promise of never changing: the table is the list of what is
   subject to it. Anything not in the table is internal and can change in any release.
