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
| 5 Payments and agreements | `unyt.payment.draft`; `agreements.list`, `validate`, `run` | `serve unyt`, `serve agreements` |

## Build and check

```bash
nix develop
cargo xtask check-pins && cargo fmt --check && cargo clippy --all-targets -- -D warnings
cargo xtask index build && cargo xtask unyt fetch
TMPDIR=/mnt/holochain/tmp CARGO_BUILD_JOBS=2 cargo nextest run --locked
nix develop .#candidate   # the same tests on Holochain 0.7.3
```

## Documents

- [Phase 1 engineering plan](docs/Holochain%20and%20Unyt%20MCP%20toolkit%20Phase%201%20engineering%20plan.md)
- [Connecting Claude Code and Claude Desktop](docs/mcp-clients.md)
- [Manual smoke test](docs/smoke-test.md)

## Security boundaries

- No toolkit key can call Unyt's spending functions. A profile may grant only the 18
  reviewed reads of the `transactor` zome (`UNYT_READS`, matched by zome name), and no
  write to it at all.
- A payment draft is a link. A person submits it in Unyt, which signs with its own keys.
- `hctk-mcp` never links the admin or execute features, and refuses to start with a
  write operation registered.
- The credentials file must stay out of the assistant's reach: it can write to the chain.
