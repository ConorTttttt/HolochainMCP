# Manual smoke test

These steps cannot run in CI: they need a real terminal, a person, or the Unyt desktop
app. Run them before a release, on a sandbox or rehearsal profile only.

## 1. Passphrase prompts

`tests/e2e/tests/approvals.rs` covers most of this in a pseudo-terminal: no echo, two entries
that differ, a wrong passphrase, Ctrl-C and a timeout. Repeat it by hand in the terminal
that you use, because each one treats the keyboard a little differently.

1. `hctk grant create_write <admin-port> --bundle <DIR> --profile <sandbox profile>`.
   - [ ] The passphrase is not echoed, and it is asked for twice.
   - [ ] Two passphrases that differ are refused, and no key is written.
   - [ ] Nothing is read from an argument or an environment variable. (Piped standard
     input is read as the passphrase on purpose, for scripts and the tests.)
2. Ask a `happ` server for a write tool, then `hctk approve <id>`.
   - [ ] The review text shows the zome, function, payload, and the bundle's path and
     digest, before the prompt.
   - [ ] Leave a prompt alone for five minutes: it gives up, sends nothing, and the shell
     still shows what you type. (The automatic test shortens the wait to two seconds.)
   - [ ] Pressing Enter on an empty prompt sends nothing.
   - [ ] A wrong passphrase sends nothing, and the record stays pending.
   - [ ] A second `hctk approve <id>` after success is refused.
   - [ ] `hctk approval verify --full` counts the writes that you approved.
3. - [ ] `grep -r` the terminal log, `~/.local/state/hctk` and the MCP client's log for
     the passphrase, the capability secret and the app token: none appears.
   - [ ] `stat -c %a` shows `600` on each credentials and approval file, and `700` on
     each directory.

## 2. Payment links in Unyt Dev

Allow for the app's documented behaviour, so it is not mistaken for a link fault:

- Run the Unyt Dev binary without `AGENT_ID` (`make launch-tauri` sets it, which turns
  off the single-instance plugin, so a link starts a second app).
- Close every form between cases. A link opens nothing while a form is open.
- The submit button works only after the form has been in front for one second.
- The app must already have joined the network in the link.

1. Draft a payment with `unyt.payment.draft` on the sandbox profile.
2. Record the payer's chain length through the admin interface.
3. `target/debug/unyt-app-dev '<link>'`.
   - [ ] The Pay form opens filled in, with "Filled in from a link".
   - [ ] Before submit, the chain length has not changed.
   - [ ] After submit, the amount on the ledger matches the draft exactly.
4. - [ ] A `https://link.unyt.dev/...` link opens Unyt Sandbox and never Unyt Dev.

## 3. MCP clients

- [ ] Claude Code: `/mcp` lists each server under its environment's name.
- [ ] Claude Desktop: the tools appear, and a call to `docs.lookup` answers with the
  network off.
