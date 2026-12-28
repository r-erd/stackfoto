# Compliance review — StackFoto (working title, formerly FastFoto Lite)

Date: 2026-12-27. Scope: readiness to make the repository public and distribute the app.
Method: source review of the repo and full git history, dependency license lookup (crates.io /
npm registry), trademark and name-availability checks, network/telemetry scan of the codebase.
This is an engineering assessment, not legal advice.

## Verdict at a glance

| Area | Status | Resolution |
|---|---|---|
| Trademark / naming | **Was: problem** | Renamed to StackFoto; non-affiliation disclaimer in README; old name only as "formerly" subtitle (nominative) |
| Code provenance | **Was: problem** | crop.rs port of Feedshot's GPL-3.0 detector → project is GPL-3.0-or-later; Feedshot credited in README |
| License | **Was: missing** | LICENSE added (GPL-3.0 text); SPDX-style notice in README |
| Third-party dependencies | OK | All permissive (MIT/Apache-2.0/BSD/Zlib), compatible with GPL-3.0; Stage 3 adds `ort` (MIT OR Apache-2.0), ONNX Runtime (MIT, statically linked), and `tinylens/image-orientation-small` int8 model (Apache-2.0, license + attribution in `src-tauri/models/`). ORT telemetry explicitly disabled. |
| Data protection (GDPR) | OK | App is fully local; no network, telemetry, or accounts — verified in code |
| Repo hygiene / PII | **Resolved** | New repo with single clean commit (noreply email); todo.md gitignored; AGENTS.md scrubbed; history free of scans/secrets |

## 1. Trademark and naming

- "FastFoto", "Epson", and "FF-680W" are marks of Seiko Epson Corporation. Using a mark **inside
  the product name** ("FastFoto Lite") is a stronger claim than descriptive use and is the main
  reason to rename before publishing.
- Precedent: the Feedshot project (Linux equivalent, GPL-3.0-or-later) was renamed from
  "FastFoto Linux" to "Feedshot" in Nov 2026 (PR #109) and carries a non-affiliation disclaimer
  in its README. Same pattern applies here.
- **Chosen name: StackFoto** (pending final confirmation). Availability checked 2026-12-27:
  - github.com/StackFoto — 404 (no such user); no notable repos named stackfoto
  - npm `stackfoto` — 404; crates.io `stackfoto` — does not exist
  - Web search: no product hits. Minor neighbour: "StackShot" (a macOS screenshot tool) —
    different niche, different word; acceptable.
  - Backup candidate: **FeederFoto** (GitHub 404, crates.io free).
  - Rejected: "Fotostapel" (name free, but it is the German marketing name of Google Photos'
    stack feature — bad discoverability), "Feedshot macOS" (see below).
- **"Feedshot macOS" rejected**: "Feedshot" is bearyjd's established project name. Using it
  would imply an affiliation or joint project that does not exist — a false-association problem
  worse than the current one — and would confuse users between two unrelated codebases
  (Python/Qt/Linux vs Rust/Tauri/macOS). It would also require the other dev's blessing to be
  defensible. The right way to honour the connection is attribution, not the name: credit
  Feedshot in the README (required anyway under GPL — see §3).
- Disclaimer to carry in the README (feedshot's wording is a good template):
  > StackFoto is an independent project. It is not affiliated with, authorised, sponsored, or
  > endorsed by Seiko Epson Corporation. Epson, FastFoto and FF-680W are trademarks or registered
  > trademarks of Seiko Epson Corporation or its affiliates, referenced here only to identify the
  > compatible scanner. All other trademarks belong to their owners.
- Keep "Epson FastFoto FF-680W" only to identify the compatible scanner (nominative use), never
  as part of the product name, bundle ID, or repo name. "formerly FastFoto Lite" as a subtitle is
  descriptive/nominative use — same as feedshot's "formerly FastFoto Linux" — acceptable.
- Rename touchpoints: `src-tauri/tauri.conf.json` (productName, window title, identifier
  `de.robinerd.fastfoto-lite` → `de.robinerd.stackfoto`), `package.json`,
  `src-tauri/Cargo.toml`, README, AGENTS.md, app icon (see §2). Note: changing the bundle
  identifier orphans `settings.json` in the old `app_config_dir` — migrate or keep the identifier.
- Hardware scope: the app is designed and **verified only for the FF-680W**. Other SANE/epsonds
  scanners may work but are untested — README states this explicitly.
- Optional due diligence: a formal trademark search (DPMAregister / EUIPO / TMview) for
  "StackFoto" in classes 9/42 — not done here; low risk for a hobby project.

## 2. Copyright and code provenance

- **`src-tauri/src/crop.rs` is documented (AGENTS.md) and commented (process.rs) as "a Rust port
  of Feedshot's detector".** Feedshot is GPL-3.0-or-later. A translation/port is a derivative
  work, so distributing it creates GPL obligations. Resolution: adopt GPL-3.0-or-later for the
  whole project (§3) and credit Feedshot in the README. This is the single biggest item in this
  review and the reason the clean-room-rewrite option exists at all.
- Facts and ideas are not copyrightable: the FF-680W firmware quirk "documented by feedshot"
  (command-gap workaround) and the general algorithm idea (background sampling → masks →
  connected components) can be used freely; only Feedshot's actual expression/code is constrained.
- **XMP metadata mimics Epson's packet** (namespace `http://fastfoto.com/1.0/`, `ff:` keys) for
  compatibility with Epson FastFoto's output. Reproducing a metadata format for
  interoperability is standard practice (Feedshot does the same), low risk, and defensible —
  but it is another reason the product name itself must not carry "FastFoto".
- **App icon**: the file set follows the Tauri template naming (`Square*Logo.png`,
  `StoreLogo.png`, Android mipmaps), but the artwork itself was inspected: a blue rounded square
  with a white "F" — a placeholder mark whose letter stands for the old name. It is not the
  Tauri logo, but it must be replaced with new artwork for StackFoto (a fresh icon can be
  generated and fed through `npx tauri icon`).
- Original code elsewhere (scanner.rs, process.rs, codec.rs, Svelte UI) shows no signs of
  copied third-party code.

## 3. Licensing

- **Recommendation: GPL-3.0-or-later.** Reasons:
  1. `crop.rs` is a port of Feedshot's GPL-3.0-or-later detector — GPL project-wide is the
     zero-work compliant option; the alternative (MIT/Apache) requires a genuine clean-room
     rewrite of crop.rs before publication.
  2. It matches Feedshot's license, keeping the two projects compatible and attribution natural.
  3. Copyleft suits a community hardware-support tool and prevents proprietary forks.
  4. Standard, OSI-approved, well understood. Downside (some commercial users avoid GPL) is
     irrelevant for a hobby macOS app.
- **The repo has no LICENSE file.** Public without a license = all rights reserved. Add
  `LICENSE` (full GPL-3.0 text) before going public.
- **Direct dependencies are all permissive** (checked against crates.io version endpoints / npm
  registry):

  | Dependency | License |
  |---|---|
  | tauri, tauri-plugin-dialog, tauri-build | Apache-2.0 OR MIT |
  | @tauri-apps/api, @tauri-apps/cli, @tauri-apps/plugin-dialog | Apache-2.0 OR MIT |
  | svelte, vite, @sveltejs/vite-plugin-svelte | MIT |
  | serde, serde_json, chrono, image, base64, libc | MIT OR Apache-2.0 |
  | filetime | MIT / Apache-2.0 |
  | rusb, objc2, objc2-foundation | MIT |
  | objc2-vision | Zlib OR Apache-2.0 OR MIT |
  | kamadak-exif | BSD-2-Clause |
  | ort, ort-sys (Stage 3; aarch64-target dependency — Intel builds skip ONNX Runtime) | MIT OR Apache-2.0 |
  | ONNX Runtime 1.31 (downloaded/static-linked by ort-sys) | MIT |
  | `tinylens/image-orientation-small` int8 ONNX (Stage 3) | Apache-2.0 |

  GPL-3.0 is compatible with all of these. Third-party notices are retained in
  `THIRD-PARTY-LICENSES.md` (Rust crates via `cargo about` using `src-tauri/about.toml`, runtime
  frontend packages, bundled model and ONNX Runtime; regenerate with
  `python3 scripts/generate-third-party-licenses.py`) and bundled into
  `StackFoto.app/Contents/Resources/` together with the project `LICENSE`. Apache-2.0 (including
  the bundled Stage 3 model) is compatible with GPL-3.0-or-later; the model's license text and
  attribution/revision are also kept beside it in `src-tauri/models/`. The model is compiled
  into the app, inference runs locally, and ORT telemetry is explicitly disabled (the ONNX
  Runtime static library is fetched at Cargo build time, not at app runtime).
- **External tools are separate processes, not linked** — no copyleft contamination:
  `scanimage` (SANE, GPL-2.0), `exiftool` (GPL/Artistic), `sips` (Apple system tool). The app
  shells out to them; users install them via Homebrew. README documents this.

## 4. Data protection (GDPR / DSGVO)

- **The app processes nothing off-device.** Verified: no HTTP client, no sockets, no fetch/XHR
  in the Rust backend or Svelte frontend; the only `http://` strings are XMP namespace URIs and
  the local Vite dev server. No telemetry, no analytics, no crash reporting, no auto-update, no
  accounts. Tauri capabilities are limited to `core:default` + `dialog:default`.
- Scanned photos are personal data (faces, handwriting on backs), but the **user is the
  controller** of their own scans; the app publishes nothing and phones home nothing. As a
  publisher with no server and no data collection, no GDPR obligations are triggered by the app
  itself.
- macOS Vision (red-eye face landmarks) runs on-device; nothing leaves the machine.
- **Repo history is clean**: no scans, no photo files, no secrets (full-history grep for
  keys/tokens/passwords found only a `Token` enum in scanner.rs). The `quality-comparison*`
  files containing real scans are gitignored and were never committed — keep it that way.
- **Commit email**: the original commits used the author's personal Gmail address. Resolution
  applied: the public repo was re-created with a single clean initial commit authored with the
  GitHub noreply address (`55588855+r-erd@users.noreply.github.com`); the old private repo
  (3 commits, no stars/forks/issues) was deleted.
- `todo.md` / `AGENTS.md` referenced personal album folders and the borrowed-scanner workflow:
  - `todo.md`: personal working list → **excluded from the public repo** (`.gitignore`), kept locally.
  - `AGENTS.md`: valuable architecture documentation → **kept, scrubbed**: album names
    generalised ("a 33-photo regression batch"), borrowed-hardware and attended-verification
    notes neutralised.
  - Note: `git rm --cached` alone does not remove files from history — the re-created repo's
    single commit simply never contains them.
- If a project website is added later: static hosting (GitHub Pages) without analytics keeps the
  privacy posture clean; avoid third-party trackers/CDNs with tracking.

## 5. Pre-publication plan (repo strategy) — EXECUTED 2026-12-27

`r-erd/fastfoto-lite` (private, 3 commits, no stars/forks/issues) was deleted and replaced by
`r-erd/stackfoto` with a single clean initial commit authored with the GitHub noreply address:

1. [x] Name confirmed (StackFoto) and license chosen (GPL-3.0-or-later)
2. [x] `AGENTS.md` scrubbed (generic album references, neutral hardware notes); `todo.md`
       excluded via `.gitignore`
3. [x] Rename applied across `tauri.conf.json`, `package.json`, `Cargo.toml`, `main.rs`,
       `App.svelte` (incl. localStorage keys), `index.html`, capabilities, EXIF Software tag;
       settings.json migration from the old bundle identifier added to `load_settings`
4. [x] New app icon generated (rounded blue square, white "S", same geometry as the old mark)
       and regenerated via `npx tauri icon`
5. [x] `LICENSE` (GPL-3.0 text) added; README rewritten with disclaimer, Feedshot credit,
       FF-680W-only verification note, and privacy statement
6. [x] Fresh repo created, single initial commit pushed, visibility flipped to public
7. [x] Old repo deleted (local `.git` backed up beforehand)

## 6. Distribution notes (not blockers)

- The app is currently unsigned/un-notarized (`tauri.conf.json` has no signing config). Fine for
  source distribution; .dmg users will hit Gatekeeper warnings (right-click → Open, or
  `xattr -dr com.apple.quarantine`). Document in README.
- README keeps the Homebrew prerequisites (sane-backends, libusb, exiftool) and the
  "quit Epson software first" requirement — both real operational constraints.
- README states verification scope: FF-680W only; other scanners untested.