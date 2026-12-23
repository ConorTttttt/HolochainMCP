# Unyt on a standalone conductor

The Unyt desktop app opens no admin port, so hctk cannot read the account in it. This guide
runs the same hApp on a conductor of its own, which hctk can read.

> **Proven on a local network only.** Joining the Unyt Sandbox network has not been tried: see
> [Results](#results). Use throwaway accounts.

**The account here is a new one.** It is not the account in your desktop app, and it cannot
become that. Never copy the app's agent key into this conductor: two conductors that write as
one agent can fork its chain, and Unyt treats a forked chain as a reason to refuse it.

## What runs

| Part | Program | Template |
| --- | --- | --- |
| Keystore | `lair-keystore` 0.9.0 | [lair.service](../contrib/standalone/lair.service) |
| Conductor | `holochain` 0.7.3 | [conductor.service](../contrib/standalone/conductor.service), [conductor-config.yaml](../contrib/standalone/conductor-config.yaml) |
| hApp | `unyt.happ` 1.0.3, from `cargo xtask unyt fetch`, which checks its digest | none |

Lair runs in its own process, so that other programs can ask it to sign. `unyt_cli` needs that
to work without adding a grant to the chain.

`tests/e2e/tests/standalone.rs` runs the same configuration and the same `hc` commands as this
guide.

## Set up

These steps need root, and the `conductor` user from step 1 of [isolation.md](isolation.md#set-up).
Take the programs from `nix develop`, which has the pinned versions.

1. **Programs.** Copy `holochain`, `lair-keystore` and `hc` where root owns them:

   ```bash
   sudo install -m 755 -t /usr/local/bin "$(which holochain)" "$(which lair-keystore)" "$(which hc)"
   ```

   These come from Nix and need its store to stay. `nix-collect-garbage` can break them.

2. **Keystore.** The passphrase protects the agent's key. Whoever can read this file and the
   `lair` directory has the account.

   ```bash
   sudo -u conductor sh -c 'cd && umask 077 && mkdir -p lair data &&
     head -c 32 /dev/urandom | base64 > passphrase &&
     lair-keystore --lair-root lair init --piped < passphrase'
   sudo -u conductor lair-keystore --lair-root /var/lib/conductor/lair url
   ```

3. **Configuration.** Fill in a copy of `conductor-config.yaml`, and install it as
   `/var/lib/conductor/conductor-config.yaml`, owned by `conductor`, mode 600.

   | Name | Value |
   | --- | --- |
   | `@ROOT@` | `/var/lib/conductor` |
   | `@LAIR_URL@` | What the last command printed |
   | `@ADMIN_PORT@` | `4444`, as in `contrib/isolation` |
   | `@BOOTSTRAP_URL@`, `@RELAY_URL@` | The servers of your network |

   For a local network, run `kitsune2-bootstrap-srv --listen 127.0.0.1:9911` and use
   `http://127.0.0.1:9911` for both. A relay without TLS also needs these lines at the end:

   ```yaml
     advanced:
       irohTransport: { relayAllowPlainText: true }
   ```

4. **Firewall.** Do step 3 of [isolation.md](isolation.md#set-up) now, before the admin port opens.

5. **Start.**

   ```bash
   sudo install -m 644 -t /etc/systemd/system lair.service conductor.service
   sudo systemctl daemon-reload
   sudo systemctl enable --now lair.service conductor.service
   ```

6. **Agent and hApp.** Create a key, and name the network in a file of roles:

   ```bash
   sudo -u conductor hc client call --port 4444 new-agent
   ```

   ```yaml
   # roles.yaml
   alliance:
     type: provisioned
     modifiers:
       network_seed: <seed>
       properties: { progenitor_pubkey: <key of the network's first agent> }
   ```

   Every agent of one network needs the same seed and the same properties, or it lands on
   another network without an error. On a new network, the first agent names itself. It must
   also define the network before anyone can trade, which `unyt_cli progenitor` does.

   Install the app, with an empty seed, because the file has it. Put both files where
   `conductor` can read them:

   ```bash
   sudo -u conductor hc client call --port 4444 install-app \
     --app-id unyt --agent-key <key> unyt.happ "" roles.yaml
   sudo -u conductor hc client call --port 4444 enable-app unyt
   sudo -u conductor hc client call --port 4444 add-app-ws 4445 \
     --allowed-origins holochain_websocket
   ```

   Do not add `--installed-app-id`: `unyt_cli` would then open a second port, which accepts
   any origin and stays.

7. **hctk.** Go on with steps 5 to 9 of [isolation.md](isolation.md#set-up), with `--app-id unyt`
   for `grant create`. Then:

   ```bash
   cd / && sudo -u hctk hctk unyt audit --full --profile /etc/hctk/profiles/<profile>.toml
   ```

## What to expect

- **After a conductor restart** the agent, the app and the app port are still there. The app
  token is not: see [the refresh](../README.md#after-a-conductor-restart).
- **After Lair restarts** the conductor connects again by itself, but the first call that signs
  fails with `BrokenPipe`. Before you repeat a write, check that it did not happen.
- **Submitting a transaction** is for a person, and never for hctk. `unyt_cli zome_call
  create_proposal` and `create_commitment` do it, with `--conductor-config` and
  `--lair-passphrase-file`. The program cannot accept a commitment.

## Results

| Date | Stage | Result |
| --- | --- | --- |
| 23 December 2026 | 1. Local network | Go. The end-to-end test passes on Holochain 0.7.3: two exchanges, `audit --full` with no findings, then the same after a restart and a token refresh, with nothing written to the chain. By hand, the two units ran without their hardening as user services: the agent and the app survived `kill -9` of the conductor. The units as root, behind the firewall, are untested |
| | 2. Admission to Sandbox | Not started: waiting for Unyt's permission |
| | 3. Sandbox network | Not started |
| | 4. Audit on Sandbox | Not started |

### What stage 2 needs

Read in the source of Unyt, its joining service and Holochain. None of it has been run.

- Sandbox asks for two things: a membrane proof, and authentication to its bootstrap server.
- Unyt's `joining-cli` gets both for a node without a screen. For `agent_allow_list` it only
  needs Lair to sign. It is under CAL-1.0: run it, and do not copy from it.
- Its documentation is behind Holochain 0.7.3 in two places. `hc sandbox call` is now
  `hc client call`, and `base64_auth_material` is now `base64_auth_material_bootstrap`.
- Its documentation says to fetch new authentication material before each conductor start.
  `conductor.service` does not do that yet.
