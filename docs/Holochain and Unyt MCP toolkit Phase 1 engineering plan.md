# Holochain and Unyt MCP toolkit: Phase 1 engineering plan

Dec 22, 2026 · @s

## Summary

Build the toolkit in Rust, as one Cargo workspace, with every tool written once as an operation and exposed through both MCP and a single `hctk` CLI. Six weeks is achievable for one developer only if day one proves the read-only boundary and the cut list in the build plan is used early.

Four findings from the current sources change the design:

1. **The version line has moved and split.** Holochain [0.7.3](https://github.com/holochain/holochain/releases/tag/holochain-0.7.3) was released on 21 December 2026. Unyt’s app still builds against 0.7.1, and [HAM](https://github.com/unytco/ham) pins `holochain_client = "=0.9.1"`. Pin the Rust library line and the conductor binary separately.
2. **The conductor can enforce read-only zome calls.** A zome-call capability grant can list the exact functions a key may call. Neither HAM signing path does this: lair signing carries the agent’s full authority, and its fallback grant covers all functions. The grant does not limit other app-interface requests; see “Where read-only is enforced”.
3. **Payment drafts need no signing code.** Unyt ships [app links](https://github.com/unytco/unyt-app/blob/main/docs/app-links.md) that open its own pay form pre-filled. A person must press submit, so the approval gate already exists outside the LLM.
4. **Fees are global, not per lane.** `unit_fees` sits in the global definition. Lanes carry service units, agreements, special agents and a validity window.

**Checked by running, 22 December 2026:** the Smart Agreement engine executes a library template natively, without a conductor; the full set of Rust pins in section 5 compiles together, including code that requests a scoped grant. **Not run:** any conductor or `hc sandbox` command. Those commands come from the 0.7.3 source and are the first thing to verify on day one.

## 1. Tech stack recommendation

Use Rust throughout Phase 1. Unyt’s typed surface (HAM, `rave_engine`, `zfuel`, `unyt_cli`) exists only in Rust, so a TypeScript core would mean re-implementing exact-decimal amounts and Smart Agreement types.

| Concern | Rust | TypeScript | Hybrid (TS shell, Rust sidecar) |
| --- | --- | --- | --- |
| Holochain client | `holochain_client` 0.9.x, same types as the conductor | `@holochain/client` 0.21.x. Types generated from Rust source arrive only in 0.22, which targets Holochain 0.8 | Two clients to keep aligned |
| Unyt types | Imported directly from `rave_engine` (MIT) | Hand-mirrored | Imported in the sidecar, mirrored again over IPC |
| Smart Agreement execution | In process | Not available | Through the sidecar |
| MCP SDK | `rmcp` 3.17, supports spec 2026-07-28 | `@modelcontextprotocol/server` 2.6, same spec | Either |
| Iteration speed | Slow cold builds: HAM alone took 4 minutes on two cores | Fast | Fast for the shell only |
| Solo maintenance | One lockfile, one test runner | One lockfile, plus hand-kept types | Two toolchains and a private protocol |

What this costs is compile time and a steeper path for contributors who only write TypeScript. Keep crates small, and keep `rave_engine` out of any crate that does not need it.

### What to wrap, call or avoid

| Component | Use | Reason |
| --- | --- | --- |
| `holochain_client` | Direct dependency of `core/conductor-client` | Provides the socket, MessagePack and signer traits. Its `ClientAgentSigner` accepts a scoped key |
| HAM | Library, for `compute_delay_ms` and the error classifiers | Its backoff timing and timeout classification are already tested. Its reconnect loop returns only a HAM connection, which cannot carry a scoped key, so write that loop in core |
| `rave_engine` | Git dependency at Unyt’s released revision | The app ships 0.16.0, while crates.io stops at 0.15.0 |
| `unyt_cli` | External process, for network set-up and as a test oracle | `ledger`, `whoami` and `credit_limit` print Rust debug text, not JSON. Its source is under FSL-1.1, so do not copy it in |
| `hc sandbox`, `hc client` | External processes in the test harness | They already manage conductors, keystores and admin calls |
| `unyt-app` source | Reference only | FSL-1.1 permits use other than a competing product. Check this before publishing anything derived from it |

**Licence boundary.** `crates/rave_engine` declares MIT in its `Cargo.toml` and carries its own `LICENSE`. Unyt’s fee calculation lives inside that crate, so the auditor may reuse or port it with the MIT notice. The function is `pub(crate)`, so it cannot simply be called. The app-link parser, `unyt_cli` and the zomes are FSL-1.1: write the link builder from `app-links.md`, and use its published example links as test data.

### MCP choices

- **Transport:** stdio only. There is no listening port to secure in Phase 1.
- **Protocol:** support 2026-07-28 and 2025-11-25. The [2026 revision](https://modelcontextprotocol.io/specification/2026-07-28/changelog) removes sessions, so any cross-call state needs an explicit handle such as `draft_id`.
- **Avoid** Roots, Sampling and Logging, which that revision deprecates. Log to stderr.
- **Elicitation is not an approval gate.** It is a prompt shown by the client, and the server cannot verify who answered.

## 2. Monorepo architecture and package boundaries

Each capability is an `Operation` that knows nothing about MCP or the command line. The two interface crates turn a registry of operations into tools or subcommands, so neither can drift from the other.

*Diagram: Control over writes sits outside the toolkit (Toolkit layers and the two external control points)*

+ AI assistant
+ Developer
+ hctk-mcp (interfaces/) · Read and draft operations only
+ hctk (interfaces/) · Same operations, plus grant and approve
+ Operation registry (core/ops)
+ holochain/ · docs-index, compat · runtime, happ-manifest
+ unyt/ · types, ledger, auditor · payment-draft, agreement-kit
+ core/conductor-client · Signs with a scoped key: listed read functions only
+ Outside the toolkit
+ Holochain conductor · Refuses any function missing from the grant
+ Unyt app · A person reviews and · submits each payment
+ AI assistant → hctk-mcp (interfaces/)
+ Developer → hctk (interfaces/)
+ hctk-mcp (interfaces/) → Operation registry (core/ops)
+ hctk (interfaces/) → Operation registry (core/ops)
+ Operation registry (core/ops) → holochain/
+ Operation registry (core/ops) → unyt/
+ holochain/ → core/conductor-client
+ unyt/ → core/conductor-client
+ core/conductor-client → Holochain conductor
+ unyt/ → Unyt app: app link

The conductor limits what the toolkit can call, and Unyt’s own app is the only place a payment can be submitted.

### Directory layout

```text
hctk/
├── flake.nix  flake.lock           # conductor line: holochain, hc, lair
├── Cargo.toml  Cargo.lock          # library line: one lock for every crate
├── profiles/                       # version + environment profiles (TOML)
│   ├── unyt-1.0.toml
│   └── holochain-0.7.3.toml
├── core/
│   ├── ops/                        # Operation trait, registry, ToolError, Effect
│   ├── profile/                    # loads and validates profiles
│   ├── conductor-client/           # connect, scoped signing, codec, retries
│   ├── approval/                   # approval records, digests, expiry, audit log
│   └── test-harness/               # sandbox lifecycle (dev-dependency only)
├── holochain/
│   ├── docs-index/                 # tool 1: build and query the pinned index
│   ├── compat/                     # tool 1: version checks
│   ├── runtime/                    # tool 2: read-only operations
│   └── happ-manifest/              # tool 4: YAML -> validated operations
├── unyt/
│   ├── types/                      # re-exports rave_engine; the only crate that names it
│   ├── ledger/                     # tool 3: balances, units, lanes, history
│   ├── auditor/                    # tool 3: fee and continuity checks, explanations
│   ├── payment-draft/              # tool 5: app links
│   └── agreement-kit/              # tool 5: template validate, run, scaffold
├── interfaces/
│   ├── mcp-host/                   # Registry -> rmcp server
│   ├── cli-host/                   # Registry -> clap commands, exit codes, --json
│   └── bin/
│       ├── hctk/                   # human CLI, including grant and approve
│       └── hctk-mcp/               # serve docs | runtime | unyt | happ | agreements
├── fixtures/                       # fixture hApp, manifests, recorded ledgers
├── tests/e2e/                      # definition-of-done tests, one file per tool
└── xtask/                          # index build, pin checks, release
```

### Dependency rules

1. `core/` depends on no other folder.
2. `holochain/` depends on `core/`. `unyt/` depends on `core/` only, never on `holochain/`.
3. Library crates never depend on `interfaces/`, `rmcp` or `clap`.
4. Only `unyt/types` names `rave_engine`, so a Unyt release changes one crate.
5. `hctk-mcp` must not link `approval`’s `execute` feature, or `conductor-client`’s `admin` feature. A CI check on `cargo tree` fails the build if it does.

### The shared contract

```rust
pub enum Effect { ReadLocal, ReadNetwork, Draft, Write }

pub struct OpMeta {
    pub name: &'static str,          // "unyt.history"
    pub summary: &'static str,
    pub effect: Effect,
    pub timeout: Duration,
}

#[async_trait]
pub trait Operation: Send + Sync {
    type In: DeserializeOwned + JsonSchema;
    type Out: Serialize + JsonSchema;
    fn meta(&self) -> &OpMeta;
    async fn run(&self, cx: &Ctx, input: Self::In) -> Result<Self::Out, ToolError>;
}
```

`Registry::for_mcp()` refuses to start if any registered operation has `Effect::Write`. `core/ops` holds an object-safe wrapper over JSON so that manifest-defined operations join the same registry.

### Where read-only is enforced

For zome calls, the enforcement point is the conductor, not the tool list. For every other app-interface request, it is the toolkit’s own code and the secrecy of the credentials file. The set-up runs once, by a person:

1. `hctk grant create --profile <name>` connects to the admin interface and generates a key pair.
2. It commits one capability grant with `GrantedFunctions::Listed`, containing only the profile’s read functions.
3. It stores the key, the capability secret and an app authentication token in a file with mode 0600.
4. `hctk-mcp` receives the app port and that file. It never receives the admin port, the Lair socket or the Lair passphrase.

A grant is a write to the agent’s source chain. HAM’s documentation warns that granting on an already-closed chain is invalid and gets the agent warranted by peers. `hctk grant create` must therefore refuse a closed chain and ask for confirmation on any live profile.

**What the grant does not cover:** a capability grant restricts zome calls only. The app authentication token also opens the rest of the app interface, and `GrantDirectSignalCapability` commits a record to the source chain with that token alone: no scoped key and no capability secret. This was confirmed on Holochain 0.7.2 on 22 December 2026, when one such request grew a chain from 5 records to 6. Two rules follow:

- `hctk-mcp` never makes this request. `AppClient` in `core/conductor-client` offers no method for it, and must not gain one for any app-interface request that writes.
- The credentials file must stay outside every path that the AI assistant can read. Anyone who can read it can write to the chain, whatever the grant lists.

**Limit of this boundary:** it holds only if the AI assistant cannot reach the admin port, the credentials file or other key files another way. An assistant with a shell under the same user account can. Run live profiles under a separate operating-system user, or run the assistant in a container.

## 3. Phased build plan, weeks 1 to 6

Each week holds 3.5 days of planned work and 1.5 days of debugging and integration buffer. The effort figures are planning estimates, not measurements.

**Day-one go or no-go, before any tool 1 work:** a 0.9.1 client reads from a 0.7.2 conductor, and the conductor refuses an unlisted write from the same key. Section 5C has the steps. Allow half a day after the toolchain and fixture hApp are ready. If either part fails, stop and redesign the boundary first.

| Week | Build | Gate at the end of the week |
| --- | --- | --- |
| 1 | Pins, profiles, CI, `core/ops`, both interface hosts, **tool 1** | Docs server answers from the pinned index with no network |
| 2 | `core/conductor-client`, `test-harness`, scoped grants | **Go or no-go:** the day-one boundary result holds in an automated test on both conductor versions |
| 3 | **Tool 2** operations, reconnect hardening, both conductor versions in CI | Runtime server survives a conductor restart |
| 4 | Local Unyt network fixture, **tool 3** | Balances agree with `unyt_cli` |
| 5 | **Tool 4** manifest, validator, dynamic operations, approval records | A second hApp works with YAML alone |
| 6 | **Tool 5** payment links, agreement kit, release | A draft opens in Unyt Dev and moves nothing |

### Definition of done

Every test below runs from a clean checkout through both `hctk` and an MCP client over stdio, and compares the two JSON outputs.

**Tool 1: pinned docs and compatibility**

- Build the index from the exact crate sources in the profile, then disconnect the network.
- A fixed set of 40 questions returns the right symbol, version and source line. It includes 10 removed names, such as `Action::signer`, which 0.7.1 replaced with `Action::author`.
- A removed name returns `SYMBOL_NOT_IN_PINNED_VERSION` with its replacement, never a near match presented as an answer.
- With a stub `holochain` 0.6.1 on the path, `hctk compat check` exits with code 3 and names the mismatch.

**Tool 2: conductor core and runtime tools**

- Start a sandbox conductor with the fixture hApp, on 0.7.2 and on 0.7.3.
- Call a listed read function. Then use the same credentials to call the fixture’s write function directly, bypassing the toolkit. The conductor must refuse it.
- Run 100 mixed reads. The source chain must be the same length before and after, checked through the admin interface.
- Kill the conductor during a call. The caller receives `CONDUCTOR_UNAVAILABLE` within the timeout, and the next call succeeds after restart.

**Tool 3: Unyt read-only and auditor**

- On a local network with one lane, one service unit and a 1% base-unit fee, complete a commitment, an accept and a receipt between two agents.
- Balance, fees owed and history match `unyt_cli zome_call ledger` and the zome’s own return values as exact strings.
- The explanation names both parties, units, amounts, the fee, the lane and the current state.
- Three tampered history fixtures (wrong fee, broken balance sequence, unknown unit) are each reported. An untouched fixture reports nothing.

The fixtures are recorded accounts. Both programs read one with `--recording <PATH>`, which is a launch flag and not a tool input, works only on a sandbox profile, and marks every result `source: recording`. What the audit cannot check, such as the opening balance of a migrated account, it lists in `not_checked`.

**Tool 4: `hApp-to-MCP` generator**

- One manifest for the fixture hApp and one for an unrelated hApp each produce a working server without Rust changes.
- A 39-byte action hash, a 64-bit integer, a timestamp and a unit payload survive a round trip.
- A write tool returns an approval request and leaves the chain unchanged.
- Editing the payload after approval, reusing an approval and using an expired one all fail.
- A manifest whose DNA hash differs from the running cell refuses to start.

The unrelated hApp is Unyt’s own release, read through `whoami` and `get_all_lane`. A server whose conductor is down does start, because each call checks the cell again when it connects. The two JSON outputs of a write tool are compared without the approval’s id and expiry time, which differ by design.

**Tool 5: payment drafts and agreement kit**

- Generated links parse under every example published in Unyt’s link documentation, and round-trip through the project’s own parser.
- On the local network, a link with the unyt-app-dev:// scheme opens Unyt Dev with the form filled. Links to link.unyt.dev open only Unyt Sandbox. The payer’s chain is unchanged until a person submits, and then the amount matches the draft.
- A live DNA hash in a rehearsal profile is refused, as is a link over 2,000 characters.
- `aggregate_payment` gives the same output locally and in Unyt’s sweettest. A template that adds amounts as floats and one with an undeclared role both fail validation.

The end-to-end script for payment links must allow for four documented app behaviours, so that they are not mistaken for link faults:

- `make launch-tauri` sets `AGENT_ID`, which turns off the single-instance plugin. On Linux and Windows, a link then starts a second app. To test hand-over to a running app, run the Unyt Dev binary without `AGENT_ID`.
- A link opens nothing while a form on the Transactions page is open, or while another link is opening. Close every form between cases.
- The submit button works only after the form has been in front, focused and visible, for one unbroken second.
- The app must already have joined the network whose DNA hash is in the link.

### Key risks

| Risk | Likelihood | Response |
| --- | --- | --- |
| HAM pins `holochain_client` 0.9.1, so 0.9.2 or later cannot share a lockfile with it | Certain | Stay on 0.9.1 crates against a 0.7.2 or 0.7.3 conductor. Prove it on day one, and copy only the small HAM helpers (MIT or Apache-2.0) if the pin blocks progress |
| Lair versions differ: HAM uses client 0.7.1, Holochain 0.7.2 and later use Lair 0.9.0 | Medium | Scoped keys avoid Lair at run time. Test Lair signing only for `unyt_cli` |
| A fresh dependency resolve breaks `rave_engine` | Observed | Seed `Cargo.lock` from `unyt-app` and always build with `--locked` |
| Local Unyt network set-up takes longer than planned | High | Limit it to two days. Then use recorded fixtures plus a read-only Unyt Sandbox agent |
| Unyt definitions expire. Each write extends them by at most 90 days, and an expired network refuses every spend | High in fixtures | Create fixtures with a fresh window, or run `progenitor extend-windows` in set-up |
| Eventual consistency makes tests flaky | High | Poll for a condition with a deadline. Never use a fixed sleep |
| Text in ledger notes or lane fields tries to instruct the model | Medium | Return it in fields marked untrusted, and keep the MCP process free of write authority |

### What to cut first

1. Agreement scaffolding. Keep validate and run.
2. Network metrics and DHT diagnostics in tool 2.
3. Documentation beyond HDK, HDI, the client and Unyt’s functions.
4. The second conductor version in CI.

Do not cut the refused-write, approval-tampering or environment-separation tests.

## 4. Interface and schema design

The generator validates a manifest, resolves it into a locked bundle, and serves that bundle through the shared runtime. It does not emit Rust source in Phase 1. The tools are still typed, because each carries full JSON Schemas, and there is no generated code to go stale.

```bash
hctk happ check  hctk.yaml                      # schema and policy validation
hctk happ build  hctk.yaml --out dist/notes     # locked bundle + MCP client config
hctk happ call   dist/notes list_notes --limit 20
hctk happ verify dist/notes <ADMIN_PORT> --inputs '{"get_note": {"hash": "uhCkk..."}}'
hctk-mcp serve happ --bundle dist/notes --profile notes-sandbox
```

### Manifest: `hctk/v1alpha1`

```yaml
apiVersion: hctk/v1alpha1
kind: HappTools

app:
  name: notes                  # tool prefix: notes.list_notes
  role: notes                  # role name from the hApp manifest
  holochain: "0.7"
  dna_hashes:                  # required; checked at start-up
    - uhC0k...

schemas:                       # JSON Schema subset, plus hc: types
  Note:
    type: object
    additionalProperties: false
    required: [title, body]
    properties:
      title: { type: string, maxLength: 200 }
      body:  { type: string, maxLength: 10000 }
  NoteRecord:
    type: object
    properties:
      hash:       { type: hc:action_hash }
      created_at: { type: hc:timestamp }
      note:       { $ref: Note }

tools:
  - name: list_notes
    description: List notes, newest first.
    zome: notes
    function: get_all_notes
    effect: read
    input:
      type: object
      properties:
        limit: { type: integer, minimum: 1, maximum: 100, default: 20 }
    payload: whole             # send the input object as the zome argument
    output: { type: array, items: { $ref: NoteRecord } }

  - name: get_note
    description: Fetch one note by its action hash.
    zome: notes
    function: get_note
    effect: read
    input:
      type: object
      required: [hash]
      properties:
        hash: { type: hc:action_hash }
    payload: { field: hash }   # the function takes a bare ActionHash
    output: { $ref: NoteRecord }
    timeout_ms: 10000

  - name: create_note
    description: Prepare a new note for human approval.
    zome: notes
    function: create_note
    effect: write
    approval: required         # the only value accepted for writes
    input: { $ref: Note }
    payload: whole
    output: { type: hc:action_hash }
```

**Rules the validator enforces**

- `effect` has no default. A write without `approval: required` is an error, and so is `approval` on a read.
- `payload` is `whole`, `{ field: <name> }` or `none`. Zome functions take exactly one argument, so this mapping must be explicit.
- With `payload: { field: <name> }`, that field must be the only input and always have a value, so that no input is dropped in silence.
- Unknown keys, duplicate keys and tool names, unresolved or circular `$ref` values, and limits that do not apply to their type are errors. All of a manifest’s problems are reported at once.
- `app.name` cannot be one of the toolkit’s own prefixes, such as `runtime` or `approval`.
- No tool may write to Unyt’s `transactor` zome, or name a function there that spends or signs. Profiles have the same rule for both grants.
- Listing a function as `read` is the developer’s claim. Holochain does not mark functions as read-only, so `hctk happ verify` calls each read on a sandbox and checks that the chain does not grow. A read that needs an input is called only if `--inputs` gives one, and is otherwise listed under `unverified`.

An input never takes an unknown field, whatever `additionalProperties` says. Output is checked against its declared type: a field that the manifest does not name is left out, or is an error under `additionalProperties: false`. A plain `integer` must fit in 53 bits, because some JSON readers round anything larger; use `hc:int64` beyond that.

### Wire types

JSON has no byte type, so an untyped JSON-to-MessagePack conversion sends hashes as text. That works for functions taking `ActionHashB64`. It also works for those taking `ActionHash` in a zome built with HDK 0.7.1, as the tool 2 tests show, because `holo_hash` 0.7.1 accepts text when it decodes a hash. Other HDK versions are untested, so typed tools still verify each hash and send the binary form below. Unyt’s `CommitmentInput` uses both types.

| Manifest type | JSON form | MessagePack form |
| --- | --- | --- |
| `hc:action_hash`, `hc:entry_hash`, `hc:agent_key`, `hc:dna_hash` | `uhCkk...` string, checksum verified | 39-byte binary |
| `hc:action_hash_b64` and its equivalents | Same string | String |
| `hc:timestamp` | RFC 3339 string | 64-bit integer, microseconds |
| `hc:int64`, `hc:uint64` | Decimal string | Integer |
| `hc:bytes` | Base64 string | Binary |
| `hc:decimal` | Decimal string, never a number | String |

### Errors

MCP tools return these as a tool result with `isError: true`, so the model can correct itself. The CLI prints the same object under `--json` and sets the exit code.

```json
{
  "code": "ZOME_CALL_UNAUTHORISED",
  "message": "The conductor refused notes.create_note for this key.",
  "retry": "never",
  "hint": "This profile is read-only. Use a tool that prepares an approval.",
  "context": { "profile": "notes-sandbox", "zome": "notes", "function": "create_note" }
}
```

| Code | `retry` | CLI exit |
| --- | --- | --- |
| `INVALID_INPUT`, `SYMBOL_NOT_IN_PINNED_VERSION` | `after_change` | 2 |
| `VERSION_MISMATCH`, `DNA_HASH_MISMATCH` | `never` | 3 |
| `CONDUCTOR_UNAVAILABLE` | `after_backoff` | 4 |
| `REQUEST_TIMEOUT` | `after_backoff` for reads, `never` for writes | 5 |
| `ZOME_CALL_UNAUTHORISED`, `POLICY_DENIED`, `ENVIRONMENT_MISMATCH` | `never` | 6 |
| `APPROVAL_REQUIRED`, `APPROVAL_EXPIRED`, `APPROVAL_DIGEST_MISMATCH` | `after_change` | 7 |
| `OUTCOME_UNKNOWN` | `never` | 8 |
| `ZOME_ERROR`, `DECODE_ERROR` | `after_change` | 9 |

A timeout does not mean the socket has failed, and reconnecting on one hides real faults. HAM already separates the two cases. A write that times out becomes `OUTCOME_UNKNOWN` and is resolved by reading the chain, never by sending it again.

### Permissions

| Effect | Available over MCP | Credential | Phase 1 scope |
| --- | --- | --- | --- |
| `read_local`, `read_network` | Yes | Scoped read grant | All profiles |
| `draft` | Yes | None | Sandbox and rehearsal. Live needs an explicit profile setting |
| `write` | Never | Separate write grant, unlocked by a passphrase | `hctk approve`, sandbox and rehearsal only |

MCP annotations such as `readOnlyHint` are set for the client’s benefit. The specification tells clients to treat them as untrusted, and nothing in the toolkit relies on them.

### Approval records

```json
{
  "id": "apr_01JFQ7",
  "environment": "rehearsal",
  "profile": "notes-sandbox",
  "dna_hash": "uhC0k...",
  "agent": "uhCAk...",
  "tool": "notes.create_note",
  "payload": { "title": "Hello", "body": "..." },
  "payload_sha256": "9f2c...",
  "expires_at": "2027-01-20T15:30:00Z",
  "state": "pending"
}
```

The stored record also has the zome and function, the bundle and its digest, the time it was made, and `record_sha256`, which covers every field except the payload. Records and `audit.jsonl` are under `$XDG_STATE_HOME/hctk/<environment>/`. A record lasts one hour, or `approval_seconds` in the profile’s `[limits]`.

The write key comes from `hctk grant create_write`, which grants only the profile’s `[grant.write_functions]` and seals the key with a passphrase. It has its own file, without an app token, and is refused on a live profile.

1. The MCP tool writes the record and returns its `id`. It holds no write credential.
2. A person runs `hctk approve apr_01JFQ7`, reads the full payload rendered by the CLI, and enters the passphrase for the write key.
3. The CLI recomputes the digest over the canonical MessagePack bytes, checks the expiry, DNA hash and agent, then marks the record `executing` before it calls the zome.
4. The record ends as `executed`, `rejected`, `expired`, `failed` or `outcome_unknown`. Each record can be used once. A marker file beside it keeps that true if an old copy of the record is put back.

`hctk approval reject` ends a record without sending it. Over MCP, `approval_list` and `approval_show` let the assistant see what became of a request.

**Limit of these checks:** the digests have no key, so they catch mistakes, stale screens and casual edits. Someone who can write to the state directory could forge a whole record. That still sends nothing without the passphrase, and the person who types it is shown what the record holds.

### Unyt payments use a different gate

Payments never enter the approval path above, and the toolkit holds no credential that can spend. `unyt.payment.draft` returns a summary, a fee estimate and an app link:

```text
https://link.unyt.dev/<dna-hash>/pay?to=<agent-key>&amount=25%20HF&memo=Order%201042
```

The person checks and submits it in Unyt, which signs with its own keystore. Limits and payee allowlists in the profile stop unsuitable drafts early. They are not a spending control, because anyone can edit a link. The real control is that no toolkit key can call `create_commitment`, `create_proposal`, `create_parked_spend` or `execute_rave`.

### Environment separation

```toml
[profile]
name = "unyt-rehearsal"
environment = "rehearsal"          # sandbox | rehearsal | live
holochain = "0.7.2"
holochain_client = "0.9.1"
rave_engine = "0.16.0"

[unyt]
dna_hash = "uhC0k..."              # must match the running cell
link_base = "https://link.unyt.dev"

[limits]
allow_drafts = true
payees = ["uhCAk..."]
max_per_draft = { HF = "50" }      # exact strings
```

- One server process loads one profile at launch. No tool can switch or list profiles.
- `live` accepts only `link.unyt.co`, `rehearsal` only `link.unyt.dev`, and `sandbox` only the `unyt-app-dev://` scheme. A mismatch stops start-up.
- Each environment has its own credentials directory, audit log and server name, such as `hctk-unyt-live` and `hctk-unyt-rehearsal`. Tool names stay the same in each, so a client that connects to two must keep them apart by server.
- Every result repeats its `environment`, so a transcript cannot confuse the two.

### Unyt read functions to grant

This is the starting list for the `alliance` role and `transactor` zome, taken from [the app source](https://github.com/unytco/unyt-app/tree/main/dnas/alliance/zomes/coordinator/transactor/src/externs):

```text
whoami                              get_ledger
get_history                         get_transaction
get_status                          get_actionable_transactions
get_parked_spend                    get_my_current_applied_credit_limit
get_all_lane                        get_current_global_definition
get_global_units_details            get_latest_conversion_sheet
get_smart_agreement                 get_all_smart_agreements
get_code_template                   get_code_templates_by_folder
get_chain_standing                  hdk_get
```

`hdk_get` lets the auditor fetch the global definition that a past transaction named, rather than the current one. Leave out `sign`: it signs any JSON with the agent’s key.

The auditor recomputes each fee as the outgoing amount times `spender_pay_percent`, rounded up and limited by `fee_cap`. It must also allow for exempt agents, the fee collector and the recovery agent, none of whom pay. Explanations come from fixed templates over these values, so no model writes the figures.

## 5. Version pinning and day-one checklist

Pin two lines. The library line follows Unyt, because its crates cannot move independently. The conductor line follows Holochain and is tested against that library line.

| Component | Library line (Unyt 1.0.3) | Conductor line, baseline | Conductor line, candidate |
| --- | --- | --- | --- |
| Holochain | 0.7.1 crates | 0.7.2 | 0.7.3 |
| HDK / HDI | 0.7.1 / 0.8.1 | 0.7.2 / 0.8.2 | 0.7.3 / 0.8.3 |
| Rust client | 0.9.1, exact | 0.9.2 | 0.9.3 |
| JavaScript client (docs index only) |  | 0.21.2 | 0.21.3 |
| Lair | 0.7.1 client | 0.9.0 | 0.9.0 |
| `rave_engine` | 0.16.0 at `5df508cf` |  |  |
| HAM | 0.3.0 at `fbb4b6eb` |  |  |
| Smart Agreement library | `b1b5b60c` |  |  |
| `unyt_cli` | 1.0.0.0 |  |  |
| Holonix |  | `a6153c51` | `818a7677` |

The baseline is 0.7.2, as in the brief and the [compatibility table](https://developer.holochain.org/resources/compatibility/holochain-0.7/). Move to 0.7.3 once the tool 2 test passes on it. Its changelog lists fixes for “database is locked” errors on app lifecycle calls and a delay of about 40 ms on the websocket, and both affect a test harness.

### A. Toolchain

```bash
nix flake init -t "github:holochain/holonix?ref=main-0.7"
nix flake lock --override-input holonix \
  github:holochain/holonix/a6153c5137e524a3fd37515db39b3e9372822967
nix develop -c holochain --version      # expect 0.7.2
nix develop -c hc --version             # expect 0.7.2
nix develop -c lair-keystore --version  # expect 0.9.0
nix develop -c rustc --version          # expect 1.95.0
```

- [ ] All four versions match
- [ ] `flake.lock` is committed
- [ ] The machine is Linux, Apple silicon or WSL2. Holonix dropped Intel Macs on 2 December 2026

Add `cargo-nextest` and `sccache` to the dev shell on day one:

- `sccache` helps after `cargo clean`, on branch switches and in CI. It does not cache incremental builds, so set `CARGO_INCREMENTAL=0` in CI only.
- Measure before adding `mold`. Rust already links with LLD by default on x86-64 Linux from version 1.90, and most of the 8-minute build is compiling dependencies, not linking.
- Daily speed depends most on keeping `rave_engine` inside `unyt/types` and running `cargo check -p <crate>`. Enforce the first with a `cargo tree` check in CI.

### B. Rust dependencies

```toml
[workspace.dependencies]
holochain_client = "=0.9.1"
ham = { git = "https://github.com/unytco/ham", rev = "fbb4b6eb8a79a507e9453b709ed00f15c5618fb4" }
rave_engine = { git = "https://github.com/unytco/unyt-app", rev = "5df508cf45b305ff94bf37577b9fc22d78cdf913" }
hdk = "=0.7.1"
hdi = "=0.8.1"
rmcp = { version = "=3.17.0", features = ["server", "transport-io", "schemars"] }
```

- [ ] Copy `Cargo.lock` from that `unyt-app` revision before the first build, then use `--locked` everywhere
- [ ] `cargo tree -d` shows one version of `holochain_client`, `holo_hash` and `holochain_wasmer_common`

Without the copied lockfile, `rave_engine` 0.15.0 failed to compile on 22 December: Cargo selected two versions of `holochain_wasmer_common` (0.0.103 and 0.0.104). With it, 0.16.0 built and ran, and this whole dependency block compiled together in just under 8 minutes on two cores.

### C. Sandbox conductor and the read-only boundary

Build a small fixture hApp first, with one read function and one write function.

```bash
mkdir -p .sandbox
echo "sandbox-only" | hc sandbox --piped -f=9000 generate \
  --in-process-lair --root .sandbox --app-id fixture -r=9001 ./fixture.happ

# in a second terminal
hc client call --port 9000 list-apps
hc client zome-call-auth --port 9000 fixture
hc client zome-call --port 9000 fixture <DNA_HASH> <ZOME> <FUNCTION> 'null'
```

- [ ] The conductor starts, and the app is listed as enabled
- [ ] A read call returns JSON
- [ ] A 40-line Rust spike commits a `GrantedFunctions::Listed` grant, then shows the read succeeding and the write refused
- [ ] Restart the conductor and record whether the app authentication token still works

The spike is the most valuable hour of the day. If the write is not refused, stop and redesign the boundary before building on it.

### D. Unyt

```bash
git clone https://github.com/unytco/unyt-app && cd unyt-app
git checkout 5df508cf45b305ff94bf37577b9fc22d78cdf913
git submodule update --init --recursive
nix develop -c make unit-test
nix develop -c make start               # two agents with the web UI
```

Take `unyt_cli` from the [`cli-v1.0.0.0` release](https://github.com/unytco/unyt-sandbox/releases/tag/cli-v1.0.0.0) and check its SHA-256 digest. Then, against the local network only:

```bash
unyt_cli --version
unyt_cli --admin-port <PORT> --app-port <PORT> --app-id <APP_ID> \
  --allow-cap-grant-signing zome_call ledger
unyt_cli --admin-port <PORT> --app-port <PORT> --app-id <APP_ID> \
  --allow-cap-grant-signing progenitor global get
```

- [ ] Two agents run and can see each other
- [ ] `unyt_cli` reads the ledger. The signing flag writes a grant to the chain, so never use it on a live agent
- [ ] Record what it takes to give the network a global definition. A fresh development network has no units or agreements. `tests/e2e/src/unyt.rs` does it from nothing
- [ ] Give the two agents a conductor each. Unyt reads the other agent’s activity from the network, and Holochain never answers that from the same conductor, so a payment between two agents on one stays “waiting” for ever
- [ ] Note the `*.unyt.dev` services are shared TestNet infrastructure. Unyt asks people not to point load tests or bots at them

### E. Smart Agreement engine

- [ ] Write a small binary that loads `library/aggregate_payment` and calls `RhaiEngine::execute`
- [ ] Confirm that it returns one allocation with the amount as an exact string

This passed on 22 December with 0.16.0, and all 26 library input schemas validated. Three details cost time: the execution code must be MessagePack-encoded, test hashes need valid checksums, and templates that read `previous_execution` need it supplied. Templates that call host functions, such as `get_data_blob`, need the engine’s `test-utils` feature and a mocked host.

**Reuse Unyt’s authoring rules.** The pinned library commit `b1b5b60c` adds an official `smart-agreement-authoring` skill and moves the repository to MIT. Index the skill, `docs/smart_agreement_rules.md` and `CONTRIBUTING.md` in tool 1. The rules document is the authority, and the skill describes how to work. In tool 5, turn the rules into checks that cite their section, and leave schema validation to `rave_engine`. The skill links to the `latest` helper reference on docs.rs, so replace that link with the pinned 0.16.0 source.

### F. MCP client

- [ ] Serve one `ping` tool with `rmcp` over stdio, and call it from the AI assistant you use daily
- [ ] Record which protocol version that client negotiates
- [ ] Confirm that nothing except protocol messages reaches stdout

## Open questions

- [ ] Does a 0.9.1 client work fully against 0.7.2 and 0.7.3 conductors? It compiles against the 0.7.3 API crates, but no call has been made.
- [ ] Will Unyt publish `rave_engine` 0.16.0 to crates.io? If so, replace the git dependency.
- [ ] Would HAM accept a caller-supplied signer? That would remove the toolkit’s own connection code.
- [ ] Which licence should the toolkit use? HAM is MIT or Apache-2.0, `rave_engine` and the Smart Agreement library are MIT, and HDK is CAL-1.0.
- [ ] Should tool 1 extend the existing [`holochain-mcp`](https://github.com/Soushi888/holochain-mcp)? Its documented sources are the `latest` HDK and HDI pages, and its last commit was in July 2025, so this plan starts afresh.

## Sources

Releases and repositories were read on 22 December 2026.

- Holochain: [0.7.3 release](https://github.com/holochain/holochain/releases/tag/holochain-0.7.3), [changelog](https://raw.githubusercontent.com/holochain/holochain/holochain-0.7.3/CHANGELOG.md), [0.7 compatibility table](https://developer.holochain.org/resources/compatibility/holochain-0.7/), [Holonix](https://github.com/holochain/holonix/tree/main-0.7), [JavaScript client](https://github.com/holochain/holochain-client-js)
- Unyt: [app source](https://github.com/unytco/unyt-app), [app links](https://github.com/unytco/unyt-app/blob/main/docs/app-links.md), [engine documentation](https://github.com/unytco/unyt-app/blob/main/docs/rave-engine.md), [HAM](https://github.com/unytco/ham), [Sandbox and CLI releases](https://github.com/unytco/unyt-sandbox), [Smart Agreement library](https://github.com/unytco/smart_agreement_library)
- MCP: [2026-07-28 changes](https://modelcontextprotocol.io/specification/2026-07-28/changelog), [tools specification](https://modelcontextprotocol.io/specification/2026-07-28/server/tools), [elicitation](https://ts.sdk.modelcontextprotocol.io/v2/servers/elicitation.md)
- Crate and package versions: crates.io and npm registries
