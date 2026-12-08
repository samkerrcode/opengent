# Releases

How OpenGent is versioned and released, how to install a release, and — for maintainers — how
to cut one.

- [Where releases live](#where-releases-live)
- [Installing a release](#installing-a-release)
- [Versioning](#versioning)
- [License files in the installers](#license-files-in-the-installers)
- [Cutting a release (maintainers)](#cutting-a-release-maintainers)

## Where releases live

Releases are published on the repository's
[GitHub Releases](https://github.com/samkerrcode/opengent/releases) page. Each one is built by
the [`Release` workflow](../.github/workflows/release.yml) from a `v*` tag on `main` and carries:

| Asset | Platform | Notes |
|---|---|---|
| `*_universal.dmg` | macOS 12+ | One image for Apple Silicon and Intel |
| `*-setup.exe` | Windows 10+ (x64) | NSIS installer; the usual choice for a personal machine |
| `*.msi` | Windows 10+ (x64) | For managed deployment (Intune, Group Policy, SCCM) |
| `SHA256SUMS.txt` | — | SHA-256 of every asset above |

There are two kinds of release:

- **Stable** (`v0.2.0`) — shown as *Latest*. This is what most people should install.
- **Pre-release** (`v0.2.0-rc.1`, `-beta.1`, `-alpha.1`) — marked *Pre-release* on GitHub and
  never shown as *Latest*. These exist to test a release before it becomes stable; expect rough
  edges and back up `~/.opengent` first.

There is no auto-updater yet: to update, download and install the newer release. Your data in
`~/.opengent` and your keys in the OS credential store are kept.

## Installing a release

Installers are **unsigned** until signing and notarization land (roadmap Phase 7), so both
operating systems warn on first launch. Verify the download first, then follow the step for
your OS.

**Verify the download** against `SHA256SUMS.txt` from the same release:

```sh
shasum -a 256 -c SHA256SUMS.txt --ignore-missing        # macOS
```

```powershell
Get-FileHash .\OpenGent_<version>_x64-setup.exe -Algorithm SHA256   # Windows; compare with SHA256SUMS.txt
```

**macOS.** Open the `.dmg` and drag OpenGent to Applications. Because the app isn't notarized,
macOS refuses to open it ("is damaged" or "cannot be opened because the developer cannot be
verified"). Clear the quarantine flag once, then launch normally:

```sh
xattr -dr com.apple.quarantine /Applications/OpenGent.app
```

**Windows.** Run the installer. On the SmartScreen prompt choose **More info → Run anyway**.
The installer downloads the WebView2 runtime if the machine doesn't have it.

## Versioning

OpenGent follows [Semantic Versioning](https://semver.org). Tags are `v<version>`.

**What the version number protects.** For a desktop app the "public API" is what users and
integrators depend on:

- the `~/.opengent` data directory and its SQLite schema (migrations are append-only, so a newer
  version always opens older data);
- the stable identities in `product.json` (`slug`, `dataDirName`, bundle `identifier`);
- the import formats, such as the `mcpServers` JSON accepted by Connections;
- once they ship, the CLI's flags and the extension (skills / hooks) interfaces.

**While the project is 0.x** (now):

| Bump | When |
|---|---|
| Minor — `0.1.0` → `0.2.0` | New features, or any breaking change. Breaking changes are called out in the [changelog](../CHANGELOG.md). |
| Patch — `0.1.0` → `0.1.1` | Bug and security fixes only. |

Versions are not tied to roadmap phase numbers. Phases and proposed features ship in whatever
order they're ready, and a minor release contains whatever has landed on `main`.

**1.0.0** is the stability commitment, not a feature count: it ships when the items above are
ones we're prepared to keep compatible, and the installers are signed and notarized (Phase 7).
From 1.0 on, new capabilities are minor releases, fixes are patches, and a major version is
reserved for breaking one of the commitments above.

**Pre-release identifiers** are `-alpha.N`, `-beta.N` and `-rc.N` only (they sort in that order
under SemVer). They exist on the *tag*; the app itself always reports the plain `X.Y.Z` it is a
candidate for, because the Windows MSI format only accepts numeric versions. So `v0.2.0-rc.1`
installs as "0.2.0" — use the release page, not the About text, to tell candidates apart.

**Published tags are immutable.** A released version is never rebuilt, moved or re-uploaded.
If a release is bad, the fix ships as the next patch version.

## License files in the installers

OpenGent is dual-licensed MIT OR Apache-2.0, and both licenses require their text to go with
every copy. So every bundle carries it:

| Where | What |
|---|---|
| `licenses/` in the app (`OpenGent.app/Contents/Resources/licenses/` on macOS, next to `OpenGent.exe` on Windows) | `LICENSE-MIT`, `LICENSE-APACHE` and `NOTICE`, copied unchanged from the repository root (`bundle.resources` in `src-tauri/tauri.conf.json`) |
| Windows `.exe` / `.msi` license page | `src-tauri/license.txt`: a one-paragraph dual-license note, the `NOTICE`, then both licenses |
| macOS `NSHumanReadableCopyright`, Windows file properties *Copyright* | `copyright` in `product.json` |

`src-tauri/license.txt` and the copyright in the Tauri overlay are generated by
`scripts/product.mjs` (`npm run gen:product`, which every `dev`, `build` and `tauri:*` script
runs first), so they are never edited by hand and not committed. The script fails the build if
`product.json`'s `copyright` isn't the copyright line in `LICENSE-MIT` and in `NOTICE`, so a
change to one has to change all three, or if a license file stops being plain ASCII (the
installers show it as-is).

`NOTICE` carries OpenGent's copyright for the Apache-2.0 option: the Apache text has no
copyright line of its own (the `[yyyy]` placeholders in its appendix are a template for source
file headers and stay as they are), and section 4(d) requires anyone who redistributes under
Apache-2.0 to keep the `NOTICE` file's attributions.

### Third-party notices

`licenses/THIRD-PARTY-NOTICES.txt` (next to the license files above) carries the license texts
of everything built into the app and the CLI. It is generated by `scripts/notices/` during
`npm run build`, which every release build runs first, and is not committed:

- **Rust crates**: the normal dependency graph of the workspace's binaries (`opengent-desktop`
  and `opengent`) from `cargo metadata --locked`, for each release target
  (`aarch64-apple-darwin`, `x86_64-apple-darwin`, `x86_64-pc-windows-msvc`), so one file
  covers every platform. Build and dev dependencies are left out; they aren't in the binaries.
- **Frontend packages**: the npm packages whose modules or assets are actually in `dist` (a
  Vite plugin reads them from the bundle), so this includes the Svelte runtime and the
  bundler's helpers, which come from devDependencies, and the KaTeX fonts.
- **Other components** no manifest describes: the Rust standard library, the SQLite
  amalgamation `libsqlite3-sys` compiles in, and Microsoft's WebView2 loader, which is
  statically linked on Windows (text in `scripts/notices/texts/WebView2-SDK.txt`).

Each entry gives the component's license expression, where its source is, and the license
files it ships. A text used by several components is printed once at the end and referenced
by number. A package that declares a license but ships no license file gets the standard text
from `scripts/notices/texts/` with the authors it declares, and says so.

The build fails if a component's license expression has no alternative made only of
licenses on the `ALLOWED` list in `scripts/notices/notices.mjs` (permissive licenses and
MPL-2.0), if no license text can be found, or if the bundle contains a module the generator
can't trace to a package. A new license means a decision first: add it to the list only if
its terms fit how OpenGent ships (for copyleft ones they don't), and add a template if
packages under it may ship no license file.

Until `npm run build` has run, `npm run gen:product` leaves a placeholder in its place, so
`npm run tauri:dev` finds the resource; the release workflow fails if a bundle would ship the
placeholder. To look at the file locally, run `npm run build` and open
`src-tauri/THIRD-PARTY-NOTICES.txt`.

The CLI is not in the release downloads yet ([#65](https://github.com/samkerrcode/opengent/issues/65)); when
it is, its archive gets the same files ([#186](https://github.com/samkerrcode/opengent/issues/186)).

## Cutting a release (maintainers)

The workflow has two modes:

| Trigger | What it does |
|---|---|
| **Run workflow** (manual, any branch) | *Dry run.* Checks versions, builds both platforms, uploads the installers as workflow artifacts. Never creates a release. |
| Push a `v*` tag | Same, plus creates a **draft** release with the installers, `SHA256SUMS.txt` and generated notes. Nothing is public until you click *Publish*. |

The version gate (`node scripts/check-release-version.mjs [tag]`, runnable locally) fails the
run unless `product.json`, `package.json`, `package-lock.json` and the workspace `Cargo.toml`
agree, and the tag is `v<that version>` with an optional `-alpha.N` / `-beta.N` / `-rc.N`.

### 1. Prepare `main`

In a `chore/release-x.y.z` PR:

1. Run the prep script:
   ```sh
   npm run release:prep -- X.Y.Z
   ```
   It bumps `product.json`, `[workspace.package]` in `Cargo.toml` and
   `package.json`/`package-lock.json`, refreshes `Cargo.lock`, renames the *Unreleased*
   heading in `CHANGELOG.md` to `## X.Y.Z — <today>` with a fresh empty *Unreleased* above
   it, and runs the version gate. It refuses a version that isn't newer than the current
   one or an empty *Unreleased* section, and a failed run leaves the files unchanged.
2. Merge once CI is green.

### 2. Dry run (optional, recommended after workflow or bundler changes)

**Actions → Release → Run workflow**, pick the branch. When it finishes, download the
`bundles-*` artifacts from the run page and install them.

```sh
gh workflow run release.yml --ref main
gh run watch
gh run download --dir /tmp/opengent-dry-run
```

A manual run only appears once `release.yml` exists on the default branch.

### 3. Release candidate

```sh
git switch main && git pull
git tag -a vX.Y.Z-rc.1 -m "vX.Y.Z-rc.1"
git push origin vX.Y.Z-rc.1
```

The run ends with a draft pre-release. Open it from the Releases page (drafts are visible to
maintainers only), download the assets and check:

- [ ] macOS: installs from the `.dmg` and launches on Apple Silicon and, if available, Intel
- [ ] macOS: on each macOS major version released since the last release (and the oldest
  supported, macOS 12), *Settings → Native tools → Sandbox* shows *On* and
  `cargo test -p agent-core seatbelt` passes. Seatbelt is undocumented and `sandbox-exec` is
  deprecated, so a new macOS can change what the profile in
  `crates/agent-core/src/sandbox/seatbelt.rs` allows or breaks
- [ ] Windows: both the `.exe` and the `.msi` install, launch and uninstall
- [ ] Windows: on Windows 11 24H2 or later (after a `mxc-sdk` bump, and on each Windows 11
  feature update released since the last release), *Settings → Native tools → Sandbox*
  shows *On* and `cargo test -p agent-core --lib sandbox::mxc -- --ignored` and
  `cargo test -p agent-core --test launcher -- --ignored sandboxed` pass, with no
  `sandbox.*` folders left in `%LOCALAPPDATA%\Packages` afterwards. On Windows 10, *Sandbox*
  shows *Unavailable* with a reason and *Run commands without a sandbox* is offered. The
  BaseContainer API is undocumented, so a Windows or SDK update can change what
  `crates/agent-core/src/sandbox/mxc.rs` allows or breaks
- [ ] macOS and Windows: canvases. On the oldest supported macOS (12), on each macOS major
  version released since the last release, on Windows 11, and after any Tauri/wry bump, the
  [canvas isolation harness](../scripts/dev/isolation-harness/README.md) passes. Build it
  with **Actions → Isolation harness build** from the release commit. At minimum, the app
  launches and a `status` run reports isolation enforced, or source-only with a reason. A new
  WebKit or WebView2 can remove an SPI the hardening relies on (canvases then fall back to
  source-only) or reopen a channel. A full run that stops at the preflight (exit code 2)
  hasn't tested anything: start the listener and run it again. The release workflow's
  *No isolation harness in the build* step must have passed
- [ ] the app reports the expected version; existing `~/.opengent` data opens
- [ ] `SHA256SUMS.txt` matches the downloaded files
- [ ] the generated notes read correctly

If something is wrong, fix it on `main` and tag `-rc.2`. Either publish the candidate (useful
when you want outside testers) or discard it — a candidate that was never published can be
removed:

```sh
gh release delete vX.Y.Z-rc.1 --cleanup-tag --yes
```

### 4. Final release

```sh
git tag -a vX.Y.Z -m "vX.Y.Z"      # same commit the last candidate passed on
git push origin vX.Y.Z
```

Review the draft, replace or extend the generated notes with the changelog section, keep the
unsigned-installer notice at the top, then **Publish release**. Stable tags become *Latest*
automatically.

### If a run fails

- **Version gate failed** — the tag doesn't match the committed versions. Delete the tag
  (`git push origin :vX.Y.Z-rc.1`; fine because nothing was published), fix, re-tag.
- **A build failed** — use *Re-run failed jobs*. If it needs a code change, fix `main` and use
  the next `-rc.N`.
- **Draft step failed because the release already exists** — delete the draft
  (`gh release delete <tag> --yes`, keeping the tag) and re-run that job.
- **A published release is broken** — don't touch the tag. Ship `X.Y.(Z+1)`; if needed, edit
  the bad release's notes to point at the fix.
