# hctk: Holochain and Unyt MCP toolkit

Two programs, built from one registry of operations:

- `hctk`, the command line for people. It alone can grant keys and approve writes.
- `hctk-mcp`, an MCP server on stdio for AI assistants. It cannot write.

| Tool | Operations | Server |
| --- | --- | --- |
| 1 Pinned docs | `docs.*`, `compat.check` | `serve docs` |
| 2 Runtime | five read-only `runtime.*` | `serve runtime` |
| 3 Unyt ledger | `unyt.balance`, `units`, `lanes`, `history`, `audit`, `explain` | `serve unyt` |
| 4 hApp to MCP | tools from a YAML manifest; writes become approval requests | `serve happ` |
| 5 Payments and agreements | `unyt.payment.draft`, `unyt.draft_match`; `agreements.list`, `validate`, `run` | `serve unyt`, `serve agreements` |

## Install

For Linux on x86-64. Nix builds (`nix build .#hctk .#hctk-mcp`) link both programs statically
against `musl`. The release archive (`nix build .#release`) contains the same binaries.
With Nix, from a checkout:

```bash
nix build .#default                       # result/bin/hctk, result/bin/hctk-mcp
nix profile install .#default             # or put both on your path
nix build .#release                       # or a tarball and its SHA256SUMS, in result/
```

The first build compiles every dependency, and needs about 5 GB in the Nix store.
Without Nix, use Rust 1.95. Plain `cargo build --release` produces dynamically linked
binaries. Build the two programs **one at a time**. Built together, Cargo gives the server
the admin features of the command line.

```bash
cargo build --release --locked -p hctk
cargo build --release --locked -p hctk-mcp
```

To install for all users:

```bash
sudo install -D -m 755 -t /usr/local/bin target/release/hctk target/release/hctk-mcp
sudo install -D -m 644 -t /usr/local/share/hctk/profiles profiles/*.toml
```

To install for your own user without `sudo`, put the programs and profiles under the same prefix:

```bash
install -D -m 755 -t "$HOME/.local/bin" target/release/hctk target/release/hctk-mcp
install -D -m 644 -t "$HOME/.local/share/hctk/profiles" profiles/*.toml
export PATH="$HOME/.local/bin:$PATH"
```

Then build the documentation index and connect a client:

```bash
hctk index build                          # to ~/.local/share/hctk; needs curl, git and tar
hctk status                               # each profile, its agent and its token
hctk mcp-config docs --client claude-code # prints a `claude mcp add` command
```

No package contains the index, because it quotes source under CAL-1.0 and FSL-1.1.

An installed copy looks for profiles in `$HCTK_HOME`, `/etc/hctk`, `share/hctk` beside its own
`bin`, and `/usr/share/hctk`, in that order. **It never looks in the current directory**, so a
cloned repository cannot bring its own. A debug build does, for work in a checkout.

## Build and check

```bash
nix develop
cargo xtask index build && cargo xtask unyt fetch
cargo xtask check-pins && cargo fmt --check && cargo clippy --all-targets -- -D warnings
export TMPDIR=/path/on/a/large/disk CARGO_BUILD_JOBS=2
cargo xtask preflight && cargo nextest run --locked       # on Holochain 0.7.3
```

The conductor tests also run on the secondary line, Holochain 0.7.2:

```bash
nix develop .#secondary
TMPDIR=/path/on/a/large/disk cargo nextest run --locked -E 'group(sandbox)'
```

`cargo xtask index build` is `hctk index build` for this checkout, and writes to `.hctk`.
`cargo xtask licences` lists the licence of every crate in the two programs.

`preflight` checks `TMPDIR`, disk space, memory and the Unyt files, and starts nothing. One
test runs three conductors, which need about 3.4 GiB of memory. Set `TMPDIR` inside the Nix
shell, which replaces the one from outside.

## Documents

- [Phase 1 engineering plan](docs/Holochain%20and%20Unyt%20MCP%20toolkit%20Phase%201%20engineering%20plan.md)
- [Connecting Claude Code and Claude Desktop](docs/mcp-clients.md)
- [Isolating the credentials from an assistant](docs/isolation.md)
- [Unyt on a standalone conductor](docs/unyt-standalone.md)
- [Manual smoke test](docs/smoke-test.md)
- [Upgrade checklist](docs/upgrade-checklist.md)

## Approving a write

```bash
hctk happ build notes.yaml dist
hctk grant create_write <admin-port> --bundle dist   # once; asks for a new passphrase
hctk approve <approval-id>                           # shows the write, then asks
hctk approval verify [--full]                        # checks the signed receipts
```

A write key names the bundles that it is for, by digest. Building a bundle again with changes
needs a new key, from `create_write --replace`, which commits one more grant. So does a key
from Phase 1, which has an older format.

## After a conductor restart

A conductor forgets its app tokens when it stops. `hctk status` then says `rejected`, and
`hctk token refresh <admin-port>` fetches another. That adds no grant and writes nothing to the
chain, and a running `hctk-mcp` uses the new token on its next call.
`contrib/isolation/hctk-token-refresh.service` does it without a person.

## Auditing a Unyt account

```bash
hctk unyt audit                 # the whole chain, back to its start
hctk unyt audit --full          # the same, without the checkpoint
```

The audit reads the source chain itself and compares it with the history that Unyt's own
zome gives. It lists every record that it could not read, and says `complete: false` if
there is one. After an audit with no findings it keeps a checkpoint in
`~/.local/state/hctk/checkpoints`, and the next one reads only what is new. A checkpoint is
a cache, not evidence: the output says whether one was used, and `--full` ignores it.

## Trying an agreement on a throwaway network

```bash
nix develop
cargo xtask unyt fetch && cargo xtask preflight
cargo run -p hctk-lab -- lockbox
```

The lab starts a local network, publishes the template from `fixtures/agreements`, runs the
agreement as `tests/lab/scenarios/<template>.json` says, and compares each run with the
native one. It takes no address, port or profile, so it cannot reach a conductor that is
already running. It is test code, and no shipped program contains it.

## Security boundaries

- No toolkit key can call Unyt's spending functions. A profile may grant only the 18
  reviewed reads of the `transactor` zome (`UNYT_READS`, matched by zome name), and no
  write to it at all.
- A payment draft is a link. A person submits it in Unyt, which signs with its own keys.
- `unyt.draft_match` returns every transaction that has the terms of a draft. Nothing in a
  transaction says which link it came from, so it never says that a draft was paid.
- `hctk-mcp` never links the admin or execute features, and refuses to start with a
  write operation registered.
- `hctk approve` refuses a bundle that the write key does not name, before it asks for the
  passphrase. Each approved write leaves a signed receipt, so putting an old record back
  does not make its approval work again.
- Receipts cannot show that the newest ones, or all of them, were deleted. `hctk approve`
  prints how many there are and the last one: check that against what you remember.
- The app token alone can commit a grant for direct signals, on Holochain 0.7.2 and 0.7.3.
  `cargo xtask check-pins` keeps that request out of the code, but not out of the hands of
  someone who has the token.
- The credentials file must stay out of the assistant's reach: it can write to the chain.
  [docs/isolation.md](docs/isolation.md) puts another user in between. `hctk doctor`, run as the
  assistant's user, tries to get past that, and exits with 6 if it can.
