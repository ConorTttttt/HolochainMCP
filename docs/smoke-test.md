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

### Every link action

Draft each link with `hctk unyt payment draft --input-json '<input>'` and the sandbox
credentials, so that hctk has checked it against the network. Open it as above. In each
form, check that it says "Filled in from a link", that every agent key shows in full, and
that nothing on the chain has changed before you submit.

| Kind | Input, besides `kind` | What opens |
| --- | --- | --- |
| `pay` | `to`, `amounts`, `memo` | The Pay form |
| `request` | `to`, `amounts`, `memo` | The Request form |
| `trade` | `to`, `give`, `get` | The trade form, as a new proposal |
| `view` | `transaction` | The transaction's details, with nothing to submit |
| `agreement_pay` | `agreement`, `role`, `amounts`, `inputs` | The agreement form |
| `agreement_request` | `agreement`, `role`, `inputs` | The agreement form, without a payment |

1. `request`
   - [ ] The form asks to be paid, and does not pay.
   - [ ] Submitting it writes a proposal, and the balance stays the same.
2. `trade`
   - [ ] What the draft lists under `give` is on the side that the person gives, and `get`
     on the other. Try one with two units on a side.
   - [ ] A trade with only `get` opens too.
3. `view`
   - [ ] The details window opens, and has no button that acts on the transaction.
   - [ ] Opened by an agent who is not a party, it first says so.
4. `agreement_pay`
   - [ ] The agreement and the role are fixed, the amount and the inputs are filled in, and
     `return_address` is empty for the person to fill in.
   - [ ] A link to an old version opens the newest, and the form says that it did. The draft
     named the same version under `newest`.
   - [ ] In Basic mode the app asks for Advanced mode, and opens nothing.
5. `agreement_request`
   - [ ] The same, for a role that takes part without paying.
6. A price, for `pay` and for `agreement_pay`
   - [ ] The form shows the price, the rate and the time of the price table beside the
     amount.
   - [ ] With a price table older than three hours, no form opens.
7. What hctk refuses, the app must refuse as well. Take a good `agreement-pay` link and
   change it by hand to name:
   - [ ] an example, a lane and a system agreement: "Agreement links open only public
     agreements".
   - [ ] a one-time agreement that has run: it says that it already ran.
   - [ ] `role=executor`, and `return_address` in `inputs`: neither opens a form.
8. `unyt.draft_match`
   - [ ] After you submit a `pay` form unchanged, the link has one more candidate.
   - [ ] After you submit the same form again, it has two, and hctk does not choose.
   - [ ] After you change the amount in the form, that transaction is not a candidate.

## 3. The audit on a real account

1. `hctk unyt audit` on a rehearsal account that has more than one page of history.
   - [ ] `complete` is `true`, or `unread` names each record that could not be read.
   - [ ] A second run says that it used a checkpoint, and gives the same result.
   - [ ] So does a run with `--full`, which says that it used none.

## 4. MCP clients

- [ ] Run what `hctk mcp-config docs --client claude-code` prints, and paste what
  `--client claude-desktop` prints. Neither needs a change.
- [ ] Claude Code: `/mcp` lists each server under its environment's name.
- [ ] Claude Desktop: quit it fully and start it again. The tools appear in an ordinary chat,
  and a call to `docs.lookup` answers. This needs the network, because the model does.
- [ ] The server itself needs no network: run the command and arguments from the Claude Desktop
  JSON with the network off, such as in a container with `--network none`, and call
  `docs.lookup` from a script.

## 5. A clean machine

On a Linux machine with neither Nix nor Rust, and ideally with a person who has not seen hctk:

- [ ] `sha256sum -c SHA256SUMS`, unpack the archive, and run `bin/hctk status` from another
  directory. It lists the shipped profiles.
- [ ] `hctk index build` works with only `curl`, `git` and `tar` installed.
- [ ] The README's "Install" is enough to get an answer from `docs.lookup` in a client.

## 6. Isolation

Run the spike in [isolation.md](isolation.md#the-spike), and note the result of each check.

## Results

| Date | Section | Result |
| --- | --- | --- |
| 23 December 2026 | 6 | Done. Part A is a go, and part B a no-go: [results](isolation.md#results) |
| 23 December 2026 | 2 | Deferred: `unyt-app-dev` was not built on the test machine |
| 23 December 2026 | 1 | Pass, on a Holochain 0.7.3 sandbox with the fixture hApp. That no argument or variable is read was checked in `--help` and the source only. The write key's own capability secret is sealed, so the logs were not searched for it |
| 23 December 2026 | 3 | Deferred: no rehearsal account on the test machine |
| 23 December 2026 | 4 | Pass, with Claude Code and Claude Desktop 19.56994.1 on Linux. `claude mcp list` was used in place of the `/mcp` screen. The server answered in a container with no network |
| 23 December 2026 | 5 | Pass in an `ubuntu:24.04` container, except the README check with a new person: still to do before a release |
