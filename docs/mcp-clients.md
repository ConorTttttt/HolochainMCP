# Connecting an MCP client

`hctk-mcp` speaks MCP on stdio and logs to standard error only. One process serves one
group of tools for one profile, and its server name carries the environment, such as
`hctk-unyt-rehearsal`. Give each environment its own entry, so that a client never
confuses them.

| Group | Command | Needs |
| --- | --- | --- |
| docs | `hctk-mcp serve docs` | the index from `cargo xtask index build` |
| runtime | `hctk-mcp serve runtime --credentials <FILE>` | a read key from `hctk grant create` |
| unyt | `hctk-mcp serve unyt --credentials <FILE>` | the same; includes `unyt.payment.draft` and `unyt.draft_match` |
| agreements | `hctk-mcp serve agreements --templates <DIR>` | a directory of templates; no network |
| happ | `hctk-mcp serve happ --bundle <DIR> --credentials <FILE>` | a bundle from `hctk happ build` |

Every group also takes `--profile <NAME|PATH>` (default `unyt-1.0`).

**Keep the credentials file out of the assistant's reach.** Anyone who can read it can
write to the chain. Do not put it inside a folder that the assistant can open, and on a
live profile run the assistant under another operating-system user or in a container.

## Claude Code

`.mcp.json` in the project, or `claude mcp add`:

```json
{
  "mcpServers": {
    "hctk-docs-sandbox": {
      "command": "/path/to/hctk-mcp",
      "args": ["serve", "docs", "--profile", "unyt-1.0"]
    },
    "hctk-unyt-rehearsal": {
      "command": "/path/to/hctk-mcp",
      "args": ["serve", "unyt", "--profile", "/etc/hctk/unyt-rehearsal.toml",
               "--credentials", "/home/hctk/.local/state/hctk/rehearsal/unyt.json"]
    },
    "hctk-agreements-sandbox": {
      "command": "/path/to/hctk-mcp",
      "args": ["serve", "agreements", "--templates", "/path/to/smart_agreement_library/library"]
    }
  }
}
```

```bash
claude mcp add hctk-docs-sandbox -- /path/to/hctk-mcp serve docs --profile unyt-1.0
```

## Claude Desktop

`claude_desktop_config.json` (macOS: `~/Library/Application Support/Claude/`,
Windows: `%APPDATA%\Claude\`) takes the same `mcpServers` object as above. Use absolute
paths: the app does not start servers from your shell, so `PATH` and `HCTK_*` variables
from your shell profile do not apply.

## What a server can never do

- `hctk-mcp` is built without the admin and execute features (`cargo xtask check-pins`
  fails the build otherwise), so it cannot grant, approve or reach an admin port.
- The registry refuses to start if any operation writes (`Registry::for_mcp`).
- A draft operation runs only if the profile allows drafts. A live profile allows them
  only with `allow_drafts = true`.
- `unyt.payment.draft` returns a link. Only a person who opens it in Unyt and submits
  the form there can move funds.
