# CI

`.github/workflows/ci.yml` runs in two tiers, so that a pull request gets its answer in about three minutes while every platform is still checked before and after a change lands.

## When each check runs

| Job | What it runs | Pull request | Push to main | Nightly (03:30 KST) | By hand |
|---|---|---|---|---|---|
| Ubuntu (Headless) | `cargo fmt --check`, clippy and tests without the GUI | ✓ | ✓ | ✓ | ✓ |
| Windows MSVC (clippy) | clippy with and without the GUI, all targets | ✓ | ✓ | ✓ | ✓ |
| Windows MSVC (test) | GUI build and tests | ✓ | ✓ | ✓ | ✓ |
| Windows GNU (clippy) | clippy with and without the GUI, all targets | | ✓ | ✓ | ✓ |
| Windows GNU (test) | GUI build and tests | | ✓ | ✓ | ✓ |
| macOS (GUI) | clippy, tests, app bundle, start check with screenshots | | ✓ | ✓ | ✓ |

- **Everyday** (pull requests): Ubuntu and Windows MSVC. Together they catch formatting, clippy and test failures on both feature sets and on the Windows GUI.
- **Heavy** (every push to main, every night, or by hand): adds the Windows GNU toolchain and macOS. These take longer and the macOS runners often wait in a queue, so a pull request does not wait for them.
- Nothing merged to main skips the heavy tier: each push to main runs every job. The nightly run also catches breakage from a new Rust release or runner image while nothing is merged.
- macOS is allowed to fail without failing the run (`continue-on-error`), as before: the app is developed without a Mac, and the job shows what breaks there.

To run the heavy tier on a branch before merging, for a change that may only break on GNU or macOS:

```sh
gh workflow run ci.yml --ref <branch>
```

## What is skipped

- A change that only touches `docs/` or Markdown files runs nothing. Anything else, including `packaging/`, runs CI.
- A new push to a pull request cancels the older run of that pull request. Every other run (main, nightly, by hand) runs on its own and is never cancelled, so each push to main gets its own heavy run.
- `main` has no required checks. If a required check is ever added, a pull request that only touches docs never gets that check and stays blocked: required checks and `paths-ignore` need to be set up together.

## Failures

A failed run on main or a failed nightly run is reported by GitHub's own Actions notifications to whoever pushed or, for the nightly run, to whoever last changed the schedule in `ci.yml`. Check the Actions tab after a merge; a red main means the next pull request should fix it first.

- macOS failures do not turn the run red and send no notification (`continue-on-error`, as before). Look at the macOS job and its `macos-start-check` artifact when a change touches the GUI.
- When GitHub has no macOS runner free, the macOS job is cancelled after waiting ("The job was not acquired by Runner"). A cancelled job is not covered by `continue-on-error`, so the run turns red and sends a notification although the code is fine. Re-run only the macOS job.
- GitHub turns off the nightly schedule by itself after 60 days without activity in the repository. Turn it back on in the Actions tab (CI → Enable workflow).

## Why it is fast

- `Swatinem/rust-cache` keeps each job's `target` folder and the Cargo registry. A run reuses the cache of the same pull request, or of main. With a warm cache only this crate is rebuilt.
- Windows clippy and tests run as separate jobs side by side instead of one after the other.
- Debug info is off in CI (`CARGO_PROFILE_DEV_DEBUG=0`, `CARGO_PROFILE_TEST_DEBUG=0`), so there is less to write and link. The macOS job keeps line tables (`line-tables-only`, as in a local build) for crash reports from the start check.
- The first run after `Cargo.lock` changes, or after a new Rust release, is cold: about 10 minutes for a pull request and 15 for the heavy tier.
- The caches of one branch take about 3.2 GB (all six jobs) and those of a pull request about 1.1 GB. GitHub keeps 10 GB per repository and drops the least recently used caches beyond that, so with many open pull requests some runs may start cold. Main's caches are least likely to go: every pull request's first run reads them, which counts as use.
