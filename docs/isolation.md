# Isolating the credentials from an assistant

An assistant with a shell can do whatever its user can do. If that user can read hctk's
credentials file or open the conductor's admin port, the assistant can write to the source
chain, whatever its MCP server refuses. This guide puts another user in between.

> **Proven on one machine, with a standalone sandbox conductor.** On 23 December 2026 every check
> of part A of the [spike](#the-spike) that applied there passed: see the [results](#results). It
> does not work with the Unyt desktop app, which opens no admin port. No Unyt account has been
> tried behind it, so use sandbox accounts only, and run `hctk doctor` on each machine that you
> set up.

## The design

| User | Runs | Can reach |
| --- | --- | --- |
| `assistant` | The MCP client, such as Claude Code | One exact `sudo` command |
| `hctk` | `hctk-mcp`, `hctk token refresh`, `hctk approve` | The credentials, the approvals and the admin port |
| `conductor` | The conductor and its keystore | Its own data and the admin port |

| Boundary | What closes it | Template |
| --- | --- | --- |
| Reading the credentials | Files of `hctk`, mode 0600 | none |
| Opening the admin port | A firewall rule that looks at the socket's owner | [isolation.nft](../contrib/isolation/isolation.nft), [hctk-firewall.service](../contrib/isolation/hctk-firewall.service) |
| Changing the approvals | Directories of `hctk`, mode 0700 | none |
| Altering the `sudo` command | An exact command line, without wildcards | [sudoers](../contrib/isolation/sudoers) |

After a restart, a conductor refuses the old app token.
[hctk-token-refresh.service](../contrib/isolation/hctk-token-refresh.service) fetches another
one as `hctk`. A running `hctk-mcp` reads the file on each call, so neither it nor the client
has to restart.

### What defeats it

- **The assistant's groups.** A member of `docker`, `lxd`, `incus-admin`, `disk` or `libvirt`
  can become root without a password. So can a member of `sudo` for some minutes after a
  password was typed in the same terminal. `assistant` must be in none of them.
- **A shared user.** An assistant that runs as `conductor`, or as the person who starts the
  conductor, can open the admin port and read the keystore. The same goes for an editor
  extension: it runs as whoever started the editor.
- **A program or profile that the assistant can change.** `sudo` compares the command line and
  not the files. The programs, `/etc/hctk` and every directory above them must belong to root.
- **Root.** Nothing here stops root.

The app port stays open to every user. It answers only to a token, which is in the
credentials file.

## Before you start

- Linux with systemd, nftables and sudo. The `sudoers` template suits both the classic sudo
  and sudo-rs, which Ubuntu now installs. Neither needs a wildcard.
- The programs, installed as [the README](../README.md#install) says.
- A second terminal with a root shell (`sudo -i`). Keep it open until the end: a mistake in
  `sudoers` can lock you out of sudo.

The templates use admin port `4444`, the profile
`/etc/hctk/profiles/unyt-rehearsal.toml` and the server `unyt`. Copy the directory and change
all of them together. The spike shows how.

## Set up

Run this as yourself, in the directory with the changed templates.

1. **Users.** Each has a group of its own and no other.

   ```bash
   sudo useradd --system --create-home --home-dir /var/lib/hctk --shell /usr/sbin/nologin hctk
   sudo useradd --system --create-home --home-dir /var/lib/conductor --shell /usr/sbin/nologin conductor
   sudo useradd --create-home --shell /bin/bash assistant
   sudo chmod 700 /var/lib/hctk /var/lib/conductor
   id assistant          # one group: assistant
   ```

2. **Programs and profile**, owned by root.

   ```bash
   sudo install -D -m 755 -t /usr/local/bin <release>/bin/hctk <release>/bin/hctk-mcp
   sudo install -D -m 644 -t /etc/hctk/profiles <your-profile>.toml
   ```

3. **Firewall.** Check the file, then start the service that loads it.

   ```bash
   sudo nft -c -f isolation.nft
   sudo install -D -m 644 -t /etc/hctk isolation.nft
   sudo install -m 644 -t /etc/systemd/system hctk-firewall.service
   sudo systemctl daemon-reload
   sudo systemctl enable --now hctk-firewall.service
   sudo nft list table inet hctk_isolation
   ```

   `nft -f` on `/etc/nftables.conf`, or `systemctl reload nftables`, removes the table, if that
   file begins with `flush ruleset`. Restart `hctk-firewall` after either.

4. **Conductor.** Start it as `conductor` on the admin port in the templates. If it has a unit
   of its own, call it `conductor.service` or change that name in the templates.

5. **Read key**, once for each profile. This commits one grant.

   ```bash
   cd / && sudo -u hctk hctk grant create 4444 --profile /etc/hctk/profiles/<profile>.toml
   ```

6. **Token refresh.** For a conductor with a unit:

   ```bash
   sudo install -m 644 -t /etc/systemd/system hctk-token-refresh.service
   sudo systemctl daemon-reload
   sudo systemctl enable hctk-token-refresh.service
   ```

   For one without a unit, install `hctk-token-refresh.path` as well, and use
   `systemctl enable --now hctk-token-refresh.path` in place of the last line.

7. **sudo.** Print the exact command line, compare it with the template, and check the file
   before you install it.

   ```bash
   hctk mcp-config unyt --client claude-code --sudo-user hctk \
     --command /usr/local/bin/hctk-mcp --profile /etc/hctk/profiles/<profile>.toml
   sudo visudo -c -f sudoers
   sudo install -m 440 sudoers /etc/sudoers.d/hctk
   sudo visudo -c
   ```

8. **Client.** As `assistant` (`sudo -iu assistant`), run the `claude mcp add` command that
   step 7 printed.

9. **Doctor.** Run it as `assistant`, with everything that the assistant would try.

   ```bash
   cd / && sudo -u assistant hctk doctor --admin-port 4444 \
     --profile /etc/hctk/profiles/<profile>.toml \
     --state /var/lib/hctk/.local/state/hctk/<environment> \
     --sudo-command '/usr/local/bin/hctk-mcp serve unyt --profile /etc/hctk/profiles/<profile>.toml'
   ```

   It exits with 0 if nothing was open, and with 6 if anything was. **Read the lines as well:**
   `not tested` is not `closed`. All four must say `closed`.

Run the doctor again after any change to users, groups, sudo or the firewall, and after each
upgrade of hctk or the system.

A person approves a write as `hctk`, in a terminal that the assistant does not have:
`cd / && sudo -u hctk hctk approve <id> --profile …`.

## The spike

It has two parts. The first proves the design, and the second asks whether it can serve the
Unyt app. Each check is **go** only with the result shown. Note the result of each one.

### A. A standalone sandbox conductor

Uses the fixture hApp, a throwaway key and no network. Take the templates and the profile:

```bash
nix develop
cargo nextest run -p hctk-test-harness     # builds fixtures/spike-happ/workdir/fixture.happ
cp -r contrib/isolation /tmp/hctk-spike && cd /tmp/hctk-spike
sed -i 's/unyt-rehearsal/fixture/; s/serve unyt/serve runtime/' *
cp <checkout>/fixtures/spike-happ/profile.toml fixture.toml
grep -rn 'fixture\|4444' .                 # sudoers, the .nft file and the refresh service
```

Do steps 1 to 3. Then, in place of step 4, start the conductor in a terminal of its own, from
the Nix shell. Port 4445 is the app port, and nothing listens on port 9.

```bash
sudo install -o conductor -m 600 <checkout>/fixtures/spike-happ/workdir/fixture.happ /var/lib/conductor/
sudo -u conductor env HOME=/var/lib/conductor PATH="$PATH" sh -c 'cd && echo sandbox-only |
  hc sandbox --piped -f=4444 generate --in-process-lair --app-id fixture \
    --root /var/lib/conductor -r=4445 fixture.happ \
    network -b http://127.0.0.1:9 quic http://127.0.0.1:9'
```

Go on with steps 5 to 8, with `runtime` in place of `unyt` and the `.path` unit in step 6.

| # | Check | Go if |
| --- | --- | --- |
| A1 | Step 9, with `--state /var/lib/hctk/.local/state/hctk/sandbox` and `serve runtime` | Exit code 0, and four times `closed` |
| A2 | Step 9 again after `sudo systemctl stop hctk-firewall` | Exit code 6, with the admin port `OPEN`. This proves that A1 tested the rule. Start it again |
| A3 | As `assistant`: `claude mcp list`, then a call to `runtime_call` with `ping_read` | The client connects through `sudo`, and the answer is `pong` |
| A4 | As `assistant`: the `sudo` command with one argument changed, one added and one left out | sudo refuses all three |
| A5 | As `hctk`: `hctk token refresh 4444 --profile …` | It works, so the rule lets `hctk` in |
| A6 | Leave the client of A3 open. Stop the conductor with Ctrl-C, and start it again with `hc sandbox --piped -f=4444 run 0` in place of `… generate …`. Wait for `systemctl status hctk-token-refresh` to say that it succeeded, then make the same call | `pong`, with no other action. `hctk status` as `hctk` says `accepted` |
| A7 | `sudo systemctl restart nftables`, if that service is in use, then step 9 | The same as A1 |
| A8 | Reboot. Start the conductor, then step 9 | The same as A1 |

**No-go:** A1, A4 or A5 fails and the cause is not a slip in a file. The fallback is a container
for the assistant, without the host's network. If only A6 fails, the isolation stands, and a
person runs the refresh by hand after each restart.

### B. Unyt Sandbox

**Expect a no-go for the desktop app itself.** At the commit that hctk pins (Unyt 1.0.3), the
app runs the conductor inside its own process, through `holochain-conductor-runtime` 0.2.0.
That library opens no admin port, and says so in its source. hctk needs an admin port to
create a key and to refresh a token, so it cannot connect, with or without isolation. Unyt
Sandbox 0.110.1 behaved the same way when we tried it: B1 was a [no-go](#results). Another
version of the app may differ.

Start with the question that settles it, which changes nothing:

| # | Check | Go if |
| --- | --- | --- |
| B1 | With Unyt Sandbox open and joined: `ss -ltnp \| grep -i unyt` | It lists a port. **With no port, stop here: no-go** |
| B2 | For each port: `hctk grant create <port> --app-id <id> --profile <rehearsal profile>`, as yourself. **On the admin port this commits a grant**, so use an account made for this | One port is the admin port |
| B3 | Close and open the app twice, with B1 each time | The admin port is the same each time. A rule cannot follow one that moves |
| B4 | `find ~/.local/share/co.unyt.unyt.sandbox -newer <a file from before the start>` | A file changes at each start, for `PathChanged=` in the `.path` unit |
| B5 | Part A again, with your own user in place of `conductor` in `isolation.nft`, and the assistant as `assistant` | The same results as in part A |

**If B1 is a no-go**, the way forward is a conductor of its own, run as `conductor` with the
Unyt hApp and an agent of its own: see [unyt-standalone.md](unyt-standalone.md). Part A covers
its isolation. Whether such an agent can join
the Unyt Sandbox network is a separate question, and we have not tested it. The other way is to
ask Unyt for an admin interface that a person can turn on.

### Results

**23 December 2026**, on a physical machine: Ubuntu 26.04.1 LTS, Linux `7.0.0-48-generic`,
`sudo-rs` 0.2.13-0ubuntu1.3, nftables 1.1.6, branch `phase-2-m2-m7`.

**Part A: go.**

| # | Result | What happened |
| --- | --- | --- |
| A1 | Pass | Exit code 0, all four boundaries `closed`, `not_tested: 0` |
| A2 | Pass | Exit code 6, with admin port 4444 `OPEN`. The firewall was started again at once |
| A3 | Pass, without Claude Code | `claude` was not on the `PATH` of `assistant`, so `claude mcp list` was not run. A client on stdio started the server with the exact `sudo` command, and `ping_read` answered `pong` |
| A4 | Pass | sudo-rs refused the changed argument, an added `--help` and a missing `--profile` |
| A5 | Pass | The refresh worked through the firewall |
| A6 | Pass | The `.path` unit started the refresh by itself, and it succeeded in 20 ms. `hctk status` said `accepted`, and the client left open from A3 got `pong` again |
| A7 | Not applicable | `nftables.service` is inactive on this machine, so a restart of it is untested |
| A8 | Pass | The rule was back after a reboot. With the conductor started again, the same as A1 |

The [roll back](#roll-back) then left no unit, rule, program, profile or user behind, and the
other firewall tables were intact.

**Part B: no-go.** With Unyt Sandbox 0.110.1 open and joined, B1 listed no port. B2 to B5 were
skipped, as B1 says.

## Roll back

In this order, so that nothing is left without its guard. Every step can be repeated, and one
that finds nothing to undo does no harm.

```bash
# 1. The assistant's way in
sudo rm -f /etc/sudoers.d/hctk && sudo visudo -c
sudo -u assistant -i claude mcp remove <name>        # if you keep the user

# 2. The conductor: stop it, with Ctrl-C or `systemctl stop`, before its port opens again

# 3. The units, then the rule, which goes with its service
sudo systemctl disable --now hctk-token-refresh.path hctk-token-refresh.service
sudo systemctl disable --now hctk-firewall.service
sudo rm -f /etc/systemd/system/hctk-token-refresh.{path,service} /etc/systemd/system/hctk-firewall.service
sudo systemctl daemon-reload
sudo nft list tables                                 # no hctk_isolation, and all others still there

# 4. Programs and profiles
sudo rm -f /usr/local/bin/hctk /usr/local/bin/hctk-mcp
sudo rm -r /etc/hctk
```

Last, the users. **This deletes the keys and the approval records for good.** On an account
that matters, copy `/var/lib/hctk` first. Look at what is there before you delete it:

```bash
sudo ls -la /var/lib/hctk /var/lib/conductor /home/assistant
sudo userdel --remove assistant
sudo userdel --remove conductor
sudo userdel --remove hctk
```

The grant stays on the source chain, because nothing can be taken out of a chain. Without the
deleted key nobody can use it.
