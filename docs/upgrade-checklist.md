# Upgrade checklist

hctk has two lines of pins that move separately. Change one at a time, on its own branch.

| Line | What it is | Now | Follows |
| --- | --- | --- | --- |
| Conductor | the `holochain`, `hc` and `lair-keystore` programs | 0.7.3, with 0.7.2 as the secondary | Holonix |
| Library | the crates that hctk links, and the Unyt source it describes | crates 0.7.1, `holochain_client` 0.9.1 | Unyt |

A newer conductor does not need newer library crates. Keep the crates at the versions that
Unyt pins, even if the conductor moves on.

## Upgrade the conductor

### Which pins move

- [ ] `flake.nix`: set `holonix-secondary` to the present `holonix` revision, and `holonix` to
  the new one. Give full commit hashes, and run `nix flake lock`.
- [ ] `flake.lock`: check that both lines have the same `nixpkgs` and `rust-overlay`. If not,
  the two shells no longer share one build, and `toolchain.rustc` may have to move.
- [ ] `profiles/unyt-1.0.toml`: `profile.holochain`, `toolchain.hc` and, if it changed,
  `toolchain.lair_keystore`. The name stays, because credentials belong to a profile name.
- [ ] `profiles/holochain-<old>.toml`: the secondary profile. Rename it to the old baseline.
- [ ] `fixtures/spike-happ/profile.toml` and `fixtures/manifests/*.toml`: the same versions.
- [ ] The versions in `core/profile/src/lib.rs` and `tests/e2e/tests/tool1_docs.rs`, which
  test the shipped profiles.
- [ ] `.github/workflows/ci.yml`: the profile of the secondary step, and the step names.

### Which tests decide

Run these in `nix develop`, with `TMPDIR` on a disk with room:

```bash
cargo run -p hctk -- compat check        # the shell has the programs that the profile names
cargo xtask check-pins
cargo xtask preflight
cargo nextest run --locked
```

Then, in `nix develop .#secondary`:

```bash
cargo run -p hctk -- compat check --profile holochain-<old>
cargo nextest run --locked -E 'group(sandbox)'
```

Every test must pass on both lines. These say the most about a conductor:

| Test | If it fails |
| --- | --- |
| `the_conductor_refuses_an_unlisted_write` | **Stop.** The read-only boundary is gone |
| `a_restart_needs_a_new_token_and_not_a_new_grant` | Grants or tokens behave differently after a restart |
| `nothing_is_granted_on_a_closed_chain` | A grant could now damage a closed chain |
| `a_second_exchange_completes_after_a_conductor_restarts` | Unyt agents cannot find each other, or lose data |
| `the_app_token_alone_still_commits_a_direct_signal_grant` | Probably good news: the gap may be closed. Read the output, then change the test, the README and section 2 of the Phase 1 plan |

## Upgrade the library line

Do this when Unyt releases an app on new crates, and not before.

### Which pins move

- [ ] `Cargo.toml`: `rave_engine`, `ham`, `zfuel`, and the `hdk`, `hdi`, `holo_hash` and
  `holochain_*` crates. Take the versions from Unyt's own `Cargo.lock`.
- [ ] `profiles/*.toml` and the fixture profiles: `[library]`, `holochain_client` and
  `rave_engine`.
- [ ] `xtask/src/unyt.rs`: the releases and SHA-256 digests of the hApp and `unyt_cli`.
- [ ] `cargo xtask index build && cargo xtask unyt fetch`
- [ ] `cargo xtask licences`: compare it with the report of the last CI run.
- [ ] `nix build .#release`. `nix/packages.nix` names the Rust version, which must stay the one
  of the development shell.
- [ ] `core/profile/src/lib.rs`: `cargo xtask check-pins` names each Unyt function that is new
  or gone. Read the source of each new one. Put it in `UNYT_REFUSED`, unless a tool needs it
  **and** it cannot write to the chain or sign. Only then does it belong in `UNYT_READS`, and
  in the shipped profiles.
- [ ] `holochain/docs-index/removed.toml`: the index build fails if an entry is out of date.

### Which tests decide

The same commands as for a conductor, and these:

- `only_the_reviewed_unyt_functions_load_as_reads`: only the reviewed functions load.
- `an_exchange_agrees_with_unyt_cli_and_the_zome`: our figures are still Unyt's.
- `no_untouched_recording_has_a_finding` and `each_changed_figure_is_reported_once`: our
  copy of Unyt's fee and balance rules still gives Unyt's figures. If Unyt changed its types,
  record the accounts again from live local networks, then read the difference:
  `cargo nextest run -p hctk-e2e --test recordings --run-ignored only`. Leave
  `fixtures/unyt/untouched.json` as it is, because it shows that format 1 still loads.
- `only_public_agreements_are_drafted_and_every_candidate_is_returned`: Unyt's agreements
  still have the versions, tags and permissions that the draft rules read.
- The three network tests of `hctk-lab`: the engine still gives natively what it gives on the
  network. If a template in `fixtures/agreements` changed in Unyt's library, copy it again.
- Compare `docs/app-links.md` in Unyt's source with `unyt/payment-draft/src/link.rs`, and
  repeat section 2 of the smoke test.

## Roll back

Nothing on a source chain depends on hctk's version, so going back is a matter of files.

1. Before the merge: drop the branch.
2. After it: revert the merge commit. The flake, the profiles and the fixtures move back
   together. Reverting only some of them makes `compat check` fail, as it should.
3. To check a fault on the old conductor first, use `nix develop .#secondary` with
   `--profile holochain-<old>`. A profile has its own credentials, so this needs a grant of
   its own.
4. After going back, rebuild the index if the library line moved: `cargo xtask index build`, and
   `hctk index build` for an installed copy.

**Conductor databases are another matter.** We have not tested whether an older conductor can
open data that a newer one has written. The tests always start with an empty one. Copy a
conductor's data directory before you upgrade a conductor that you care about.
