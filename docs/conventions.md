# Development conventions

[中文](conventions.zh-Hans.md)

Coova Studio's conventions, with one difference: FinchGram is open source, so its source, its vendor
builds and its releases all live in this one repository.

## 1. Every third-party dependency ships with the app, built from pinned sources

### Rules

- The app talks to Telegram only through the finchgram-tdlib it ships with. It never looks in the
  PATH, in Homebrew, or anywhere else on the user's machine. A missing copy is a packaging error:
  the UI reports it, and there is no fallback of any kind.
- The app a user receives already contains every dependency. Nothing has to be installed or
  downloaded.
- finchgram-tdlib is built from source by this repository's vendor build,
  `vendor/tdlib/build.sh`. The TDLib commit, the OpenSSL version and its SHA-256, and the
  oldest macOS are pinned at the top of that script. All third-party libraries are linked
  statically: the program depends only on what ships with macOS, and the script checks that
  (`otool -L`), checks the version, and runs a smoke test.
- CI builds it on a clean runner and publishes it as a release of this repository, from a tag such
  as `tdlib-1.8.67-1` (`.github/workflows/tdlib.yml`). No third-party prebuilt binaries are
  used.
- The binaries are not in git. Every developer runs `scripts/fetch-tdlib.sh` once, which downloads
  the pinned release into `vendor/tdlib/bin/` (in .gitignore) and checks its SHA-256; a mismatch
  fails.
- Upgrading means changing the pinned block of `vendor/tdlib/build.sh` and pushing a new
  tdlib-* tag, then changing the release tag and SHA-256 in `scripts/fetch-tdlib.sh` and
  `TDLIB_VERSION` in `src/telegram/mod.rs` (and `src/telegram/api.rs`, when td_api.tl changed
  anything we read). Once committed, everyone re-runs the script and lands on the same version;
  rolling back works the same way.
- `build.rs` copies `vendor/tdlib/bin/finchgram-tdlib` next to the executable (`target/debug/` or
  `target/release/`), so `cargo run` and the packaged app use exactly the same program. When it is
  missing, the build fails and says to run the script first.
- To try a change to the vendor build, build it locally: `vendor/tdlib/build.sh`, then
  `vendor/tdlib/build.sh install`. A release never contains a program built on a developer's
  machine.

### Why

- **A controlled version**: every developer, every build and every user runs the same TDLib, so
  behaviour is consistent and problems are reproducible. The types in `api.rs` match exactly that
  version.
- **Upgrade any time**: changing one block moves to a new version, and rolling back is as easy.
- **Easy collaboration**: clone, run the script once, done. Nobody compiles TDLib unless they
  change it.
- **Nothing for users to worry about**: what is on their machine does not matter.

### Every future external dependency follows the same pattern

Another program, a library, a font or a data file: it gets a folder `vendor/<name>/`, with a script
that builds or downloads it from pinned versions and hashes, and it ships with the app. The script is
in git; what it builds or downloads is not. Never depend on anything already
on the user's machine, and never add a "use the system copy if ours is missing" escape hatch. What
is part of every copy of a supported OS may be used (zlib and the system frameworks on macOS).

The UI fonts follow it: `scripts/fetch-fonts.sh` downloads them from a pinned google/fonts commit
into `vendor/fonts/` and checks their SHA-256, `src/fonts.rs` compiles them into the executable, and
`build.rs` stops early when they are missing. The icons are small SVG files (Phosphor, MIT), kept in
git in `ui/icons/` exactly as they came, with their licence, as Coova Studio keeps its icons.

libmpv follows it as finchgram-tdlib does: `vendor/mpv/build.sh` builds mpv and the libraries it needs
(FFmpeg, libplacebo, and libass with FreeType, FriBidi and HarfBuzz) from pinned versions and
SHA-256, statically into one `libmpv.2.dylib` that depends only on macOS; the script checks that
(`otool -L`) and plays a short raw video as a smoke test. CI publishes it from an `mpv-<version>-<n>`
tag (`.github/workflows/mpv.yml`), and `scripts/fetch-mpv.sh` downloads the pinned release into
`vendor/mpv/bin/`. `build.rs` links it from there and copies it next to the executable; the bundle
carries it in `Contents/Frameworks/`, where the executable's run path finds it and nowhere else.

Skia, which draws the window, follows it too, though it comes in through a crate: skia-bindings,
which Slint's Skia renderer brings, would download an archive of Skia from rust-skia's own releases,
or build Skia from sources it downloads. `vendor/skia/build.sh` builds that very archive (Skia's
static libraries with their Rust bindings) from pinned commits, with the `Cargo.lock` beside it for
the crates the build itself uses; CI publishes it from a `skia-<skia-bindings version>-<n>` tag
(`.github/workflows/skia.yml`), and `scripts/fetch-skia.sh` downloads the pinned release into
`vendor/skia/bin/` and writes `.cargo/config.toml` (not in git: it holds this machine's path), which
tells the crate where the archive is. Cargo.toml forbids the crate to build Skia itself
(`no-compile`), and `build.rs` stops a build that was not told ([skia.md](skia.md)).

## 2. One repository

- The source, the vendor builds (`vendor/`) and the releases are all here, in public. Coova
  Studio splits them into three repositories because its source is private; FinchGram has no reason
  to.
- Tags: `v<version>` for the app, `tdlib-<version>-<n>` for finchgram-tdlib, `mpv-<version>-<n>`
  for libmpv and `skia-<version>-<n>` for Skia (`<n>` counts rebuilds of the same version).
- Vendor releases are published with `--latest=false`, so this repository's "Latest release" is
  always the newest app, which installed copies look for to update themselves.
- Binaries live in releases, never in git history: `vendor/*/bin/`, `vendor/*/work/`,
  `vendor/*/dist/`, `dist/` and `target/` are in .gitignore.
- The UI is a package of its own, `crates/finchgram-ui/`: its build.rs compiles `ui/app.slint`, with
  the translations of `lang/` bundled in, into a single Rust file of about a million lines. Inside
  the app's package, that file was compiled again with every change to the app's Rust, and twice
  for every check (the app and its tests, by build and by clippy alike); on its own it is compiled
  once for all of them, and again only when `ui/` or `lang/` change. A development build keeps
  only its line tables (`[profile.dev.package.finchgram-ui]` in Cargo.toml).
- Cargo never deletes an old build cache, and the UI's is large: run
  `cargo clean -p finchgram -p finchgram-ui` now and then (on 2026-11-07 the stale caches had
  grown to 1.5 TB). The third-party crates' builds are kept, so only FinchGram's own two packages
  compile again.

## 3. Release first, test the installed app

As in Coova Studio.

- The app is tested the way users get it: install the release and use it. Releasing is cheap and
  can happen many times a day.
- Every release goes through `scripts/release.sh`; nothing is published by hand. The version in
  `Cargo.toml`, the git tag `v<version>` and the GitHub release are one and the same thing.
- Releases are built by GitHub Actions (`.github/workflows/release.yml`) from the tagged commit on
  clean runners, never on a developer's machine, with the pinned finchgram-tdlib fetched by the same
  script everyone uses. The workflow runs `scripts/bundle.sh`, which is also how to try the
  packaged app locally; a local bundle is never released. Every Action the workflows use (checkout,
  the Rust toolchain, the caches, the artifacts) is pinned to a commit by its full SHA, the version
  beside it, never to a tag or branch that can be moved: what runs on the runner that signs
  releases is what was reviewed. To update one, change the SHA.
- Two jobs, both on GitHub's own runners, which cost nothing for a public repository. The build
  job compiles and bundles, with only the Telegram api_id and api_hash, which are in the app
  anyway. The publish job, on a fresh runner, signs the bundle with the Developer ID
  (`scripts/sign.sh`), has Apple notarize it, signs `SHA256SUMS` and publishes: the three keys are
  never on a machine that ran the build's third-party code (the crates' build scripts and macros),
  and a publish that failed (at Apple's notary, say) can be re-run alone, without compiling again,
  while the build's bundle is kept (a day). Rulesets let only the maintainer (the repository's
  admins) create, update or delete branches and tags, so that no other actor can put a workflow
  of its own where the keys are. `check.yml` runs on the same free runner.
- A release took one to three and a half hours on the free runner (3 cores, 7 GB of memory): 53
  to 95 minutes in October 2026, up to 3 hours 39 minutes in November, and once the runner ended
  the build after an hour (the first try of v0.8.3); so the maintainer starts one before the
  night. Why it took so long was measured on 2026-11-29 (docs/skia.md, The move to Slint 1.19): the
  UI is a million lines of generated Rust in one crate, and with Slint 1.18 rustc held 25 GB while
  it compiled that crate and 19.5 GB in the link, on a runner with 7, after which dsymutil worked
  for 24 minutes on one core. More cores would have changed nothing; memory, everything. Since
  0.9.0 (Slint 1.19, and no line tables for the UI crate) the build holds 16 GB at most, and takes
  under five minutes on a Mac with memory to spare, where it took 35. The free runner still has
  less memory than the build wants. From 2026-10-26 to 2026-11-01 the build job ran on a Blacksmith
  runner (an Apple M4 with 6 cores and 24 GB, paid by the minute): 22 minutes, but about $1.80 a
  release once its free minutes were used, and the maintainer dropped it for the cost.
- Artifacts count against the organization's Actions storage, 0.5 GB a month on GitHub's Free plan,
  measured by the hour (on 2026-10-26 a week of release copies, 4.2 GB, had used 90% of a month's):
  a release keeps no artifact (its files are on its release page), the bundle the build job hands
  to the publish job is deleted once published, and a run started by hand keeps its files three
  days.
- Every release is signed: CI signs `SHA256SUMS` with an Ed25519 key that only CI has (the
  `RELEASE_SIGNING_KEY` secret, backed up in the release manager's keychain as "FinchGram release
  signing key"), and the app installs no update it cannot verify with the public keys compiled
  into it (`release-signing.pub`). `crates/finchgram-release-sign/` makes the key pair
  (`keygen`) and is what CI signs and verifies with; it is a package of its own so that the
  publish job builds it in a minute, without the app's dependencies. To rotate the key: add the new public key as a
  second line of `release-signing.pub`, ship a version, switch the secret, then remove the old line.
- The installed app updates itself (`src/update.rs`): once a day at a random moment
  (`check_for_updates` in settings.toml turns it off) and from Help → Check for Updates…. It
  verifies the signature first, then the zip's SHA-256 against the signed list; the zip name it
  expects comes from the version, so an old signed list cannot be replayed under a newer tag.
- The update path is part of the product and must keep working from every released version to the
  next. Never change the asset names, the `SHA256SUMS` format, the signing key or the repository
  without first shipping a version that understands the new layout.
- CI signs the app with North Brookville LLC's Developer ID Application certificate (team
  S7W3MG9276; the certificate expires on 2027-11-20 and is then replaced by a new one of the same
  team, which changes nothing for users), with the hardened runtime and a timestamp. macOS ties
  what the user allowed an app (Screen Recording, for the screenshot tool) to its signature's
  team, so the permission stays across updates and certificates; an ad-hoc signature is new with
  every build, which is how every update once lost it. The certificate and its key exist only as
  the secrets `CODESIGN_CERTIFICATE` (a base64 .p12, Apple's Developer ID G2 intermediate inside)
  and `CODESIGN_CERTIFICATE_PASSWORD`, backed up in the maintainer's login keychain; without them
  (a fork) the workflow signs ad hoc and says so. From v0.3.2 to v0.4.16 the app was signed with
  a self-signed certificate ("FinchGram"); the switch cost every user the Screen Recording
  permission once.
- Every release is notarized: the workflow submits the signed app to Apple with `notarytool` (an
  App Store Connect API key, the secrets `NOTARY_KEY`, `NOTARY_KEY_ID` and `NOTARY_ISSUER_ID`),
  staples the ticket into the bundle and asks Gatekeeper's own verdict (`spctl`) before the zip is
  made, so a downloaded copy opens without a question. Without those secrets (a fork) the app
  ships signed but not notarized, and macOS asks once on the first launch. Locally,
  `SIGN_IDENTITY="Developer ID Application: …" scripts/bundle.sh` signs the same way, without
  notarizing.
- Every release keeps its symbols: `finchgram-<version>-macos-arm64.dSYM.zip`, the names and line
  tables of exactly that binary, next to the app in the release and in `SHA256SUMS`. The app itself
  stays stripped. `scripts/crash-report.py` reads a crash report with them (docs/crash-reports.md).

## 4. Telegram API credentials

- FinchGram has its own api_id and api_hash from my.telegram.org. They are never in the
  repository: the release workflow takes them from its secrets (`FINCHGRAM_API_ID`,
  `FINCHGRAM_API_HASH`) and passes them to the compiler; developers set the same two variables to
  their own when building.
- A build without them runs and says on its window that it has no API ID. It never falls back to
  anybody else's.
- In development, Telegram's test servers keep real accounts out of the way: start the app with
  `FINCHGRAM_TEST_DC=1` (it has a database of its own, `tdlib-test`).
