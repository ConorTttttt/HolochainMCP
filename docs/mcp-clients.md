# Connecting an MCP client

`hctk-mcp` speaks MCP on stdio and logs to standard error only. One process serves one
group of tools for one profile, and its server name carries the environment, such as
`hctk-unyt-rehearsal`. Give each environment its own entry, so that a client never
confuses them.

| Group | Command | Needs |
| --- | --- | --- |
| docs | `hctk-mcp serve docs` | the index from `hctk index build` |
| runtime | `hctk-mcp serve runtime --credentials <FILE>` | a read key from `hctk grant create` |
| unyt | `hctk-mcp serve unyt --credentials <FILE>` | the same; includes `unyt.payment.draft` and `unyt.draft_match` |
| agreements | `hctk-mcp serve agreements --templates <DIR>` | a directory of templates; no network |
| happ | `hctk-mcp serve happ --bundle <DIR> --credentials <FILE>` | a bundle from `hctk happ build` |

Every group also takes `--profile <NAME|PATH>` (default `unyt-1.0`).

**Keep the credentials file out of the assistant's reach.** Anyone who can read it can
write to the chain. An assistant that runs as your own user can read every file of yours.
[isolation.md](isolation.md) shows how to start the server as another user, and `hctk doctor`
tests it.

## Print the configuration

`hctk mcp-config` prints what a client needs, and changes nothing. Every path in it is
absolute, because a client starts the server from any directory and without your shell's
`PATH` or `HCTK_*` variables.

```bash
hctk mcp-config docs --client claude-code
hctk mcp-config unyt --client claude-code --profile /etc/hctk/profiles/unyt-rehearsal.toml
hctk mcp-config agreements --client claude-code --templates smart_agreement_library/library
hctk mcp-config happ --client claude-desktop --bundle dist
```

The server is `unyt` if you name none. `--credentials` is needed only if the file is not in the
default place, `~/.local/state/hctk/<environment>/<profile>.json`. `--command` names another
`hctk-mcp` than the one beside `hctk`. Notes go to standard error, so the output can be piped.

## Claude Code

`--client claude-code` prints one command. Read it, then run it:

```bash
claude mcp add hctk-docs-sandbox -- /usr/local/bin/hctk-mcp serve docs --profile unyt-1.0
```

It adds the server for you, in the current project. Add `--scope user` before the name for all
projects. `claude mcp list` then shows whether it connects.

With `--sudo-user hctk`, the server runs as that user:

```bash
claude mcp add hctk-unyt-rehearsal -- sudo -n -u hctk /usr/local/bin/hctk-mcp serve unyt --profile /etc/hctk/profiles/unyt-rehearsal.toml
```

This needs a `sudoers` rule with exactly the same command line, which `mcp-config` prints on
standard error. It also warns about each file that a user other than root can change.

## Claude Desktop

`--client claude-desktop` prints JSON for `claude_desktop_config.json` (macOS:
`~/Library/Application Support/Claude/`, Windows: `%APPDATA%\Claude\`, Linux:
`~/.config/Claude/`):

```json
{
  "mcpServers": {
    "hctk-docs-sandbox": {
      "command": "/usr/local/bin/hctk-mcp",
      "args": ["serve", "docs", "--profile", "unyt-1.0"]
    }
  }
}
```

If the file already has `mcpServers`, add the entry to it by hand. Keep the app's
other settings. Then quit the app fully and start it again: closing its window may not be enough.
`hctk happ build` writes the same JSON for its bundle, in `mcp.json`.

## What a server can never do

- `hctk-mcp` is built without the admin and execute features (`cargo xtask check-pins`
  fails the build otherwise), so it cannot grant, approve or reach an admin port.
- The registry refuses to start if any operation writes (`Registry::for_mcp`).
- A draft operation runs only if the profile allows drafts. A live profile allows them
  only with `allow_drafts = true`.
- `unyt.payment.draft` returns a link. Only a person who opens it in Unyt and submits
  the form there can move funds.
