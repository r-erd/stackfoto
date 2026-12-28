<p align="center">
  <img src="assets/hero.png" alt="StackFoto — feature overview" width="100%">
</p>

# StackFoto

A fast, native macOS app for the **Epson FastFoto FF-680W** photo scanner — a replacement for
Epson's own software, built for stack-feeding photos with live thumbnails as each page finishes.

![macOS](https://img.shields.io/badge/macOS-Apple%20Silicon%20%2F%20Intel-black?logo=apple&logoColor=white)
![Rust](https://img.shields.io/badge/Rust-2021-ed?logo=rust&logoColor=white)
![Tauri](https://img.shields.io/badge/Tauri-2-ffc131?logo=tauri&logoColor=black)
![Svelte](https://img.shields.io/badge/Svelte-5-ff3e00?logo=svelte&logoColor=white)
![License: GPL-3.0-or-later](https://img.shields.io/badge/license-GPL--3.0--or--later-blue)

> Status: **done** — built for and used in my own photo archive. Use it, open issues, or fork it
> however you like. Verified only with the **Epson FastFoto FF-680W**; other SANE/epsonds
> scanners may work but are untested.

StackFoto is an independent project. It is not affiliated with, authorised, sponsored, or
endorsed by Seiko Epson Corporation. Epson, FastFoto and FF-680W are trademarks or registered
trademarks of Seiko Epson Corporation or its affiliates, referenced here only to identify the
compatible scanner. All other trademarks belong to their owners.

## Screenshots

<table>
  <tr>
    <td align="center" width="50%">
      <img src="assets/app-dark.png" alt="StackFoto main window in dark mode" width="100%">
      <br><sub>Main window — dark mode</sub>
    </td>
    <td align="center" width="50%">
      <img src="assets/app-light.png" alt="StackFoto main window in light mode" width="100%">
      <br><sub>Main window — light mode</sub>
    </td>
  </tr>
  <tr>
    <td align="center" width="50%">
      <img src="assets/preview-dark.jpg" alt="Scanned photo preview in dark mode" width="100%">
      <br><sub>Preview — scanned print, dark mode</sub>
    </td>
    <td align="center" width="50%">
      <img src="assets/preview-light.jpg" alt="Scanned photo preview in light mode" width="100%">
      <br><sub>Preview — scanned print, light mode</sub>
    </td>
  </tr>
</table>

## Why

The SANE `epsonds` backend already speaks the FF-680W's protocol, but raw `scanimage` output is
not a photo-archiving workflow: no cropping, no back-side pairing, no batch metadata, no
Epson-compatible files. StackFoto re-implements the FastFoto-style features people actually buy
the scanner for — in open code, running entirely on your Mac.

## Features

- One big Scan button; pages appear **live** in a thumbnail strip while the ADF is still feeding
- Batch metadata per stack: year/month taken, topic/album, camera — shapes the Epson-style
  session folder (`1987_June_Holiday/`), matching file prefix, a `metadata.json` sidecar, EXIF
  tags (DateTimeOriginal, Model, ImageDescription) and the file date. Month accepts 1–12;
  Year → Tab → Month → Return starts scanning. The default output is `~/Pictures/FastFoto`,
  shared with Epson FastFoto; installations using the old `FastFotoLite` default migrate to it
- **System, Light, and Dark appearance modes**, with System following macOS automatically
- Software **auto-crop** to the photo edge and hardware **de-skew**
- **Duplex by default**, with face-up and face-down feed modes. Back retention is selectable:
  Auto moves blank backs to `_backs/`, Always saves every back, and Never omits encoded backs
- **Auto-enhance** with an anchored midtone curve (black/white stay fixed, hues preserved),
  optional guarded **advanced color restoration**, and optional landmark-based **red-eye correction**
- **Unprocessed-color copies kept** — the plain and `_a` files share crop/orientation and full
  metadata. Optional raw retention stores every original PNM in a hidden `.raw/` folder
- USB scanner preflight/recovery plus explicit Read/Apply controls for the live sleep and AC
  power-off timers, with capability validation and readback verification
- Photo and **scan-run folder views**; open any run to browse its pages with cached thumbnails
- Responsive in-app preview with Original/Enhanced switching when both copies exist, arrow-key
  navigation, reveal in Finder, and asynchronous left/right rotation with visible progress.
  Manual rotation keeps original and enhanced copies aligned
- 300/600 dpi, Color/Gray/B&W, JPEG/HEIC/PNG
- Scan-size presets (safe 250 mm, 4×6″, 5×7″, full length) plus a custom feed-length window
- **Private by design**: no network access, no telemetry, no accounts — verified in code

## Requirements

- macOS (Apple Silicon or Intel)
- `brew install sane-backends libusb exiftool` (uses the `epsonds` backend for the FF-680W;
  ExifTool is required for HEIC metadata)
- Quit Epson FastFoto.app / Epson Scan 2 before scanning — they claim the USB device exclusively

## Build

```sh
npm install
npx tauri build
```

Produces `StackFoto.app` and a `.dmg` under `src-tauri/target/release/bundle/`. The builds are
currently unsigned, so macOS will ask for confirmation on first open (right-click → Open, or
`xattr -dr com.apple.quarantine <app>`).

## Develop

```sh
npm install
npx tauri dev
```

## How it works

Tauri 2 + Svelte 5. The Rust backend shells out to `scanimage --batch=<dir>/<prefix>_%04d.pnm
|--batch-print ...`; scanimage prints each filename to stdout when the page file is complete,
which drives the live `scan-page` events (with a small JPEG thumbnail generated in Rust).
Scanner errors (busy, jam, empty ADF) are collected from stderr and shown in the UI.
JPEG and PNG are encoded directly in Rust. HEIC uses macOS ImageIO through `sips`, with ExifTool
preserving Epson-compatible XMP metadata; previews and manual edits decode HEIC through the same
codec layer.

### What the processing options actually do

Every finished page goes through a small pipeline (`src-tauri/src/process.rs`) before its
thumbnail appears:

- **Auto-crop** — the scan is downscaled to ~1000 px. Five of seven adjacent rows/columns
  must contain image texture or edges, rejecting flat scanner bands and isolated strip
  boundaries. If that abstains, a conservative RGB/edge fallback handles large, shaded scanner
  borders. At least three sides need scanner margins; already-tight photos stay untouched.
  A 33-photo real-batch regression covers eight formerly uncropped scans and verifies that
  the other 25 photos remain unchanged.
- **De-skew** — a hardware feature of the FF-680W (`--adf-skew`), done inside the scanner.
- **Auto-enhance** — an anchored gamma curve lifts midtones while keeping black and white
  fixed. One shared factor is applied to all three color channels of each pixel, preserving
  hues. Flat/no-op images do not get a duplicate `_a` or a false enhancement XMP flag.
- **Back sides** — Auto downscales each back to 256 px grayscale and measures it: if it is
  almost white on average, has under 2% dark pixels, and under 1.5% strong edges, it counts as
  blank and is moved to `_backs/`. Always retains every encoded back. Never writes no encoded
  back. Backs are never cropped, rotated, enhanced, restored, or red-eye corrected.
- **Advanced color restoration** (off) — clips 0.5% histogram tails, caps contrast gain, and
  balances channels only when neutral pixels show cast evidence. Monochrome and dominant-color
  scenes retain their tone; saturation recovery is capped at 1.15×.
- **Red-eye correction** (off, experimental) — uses macOS Vision face landmarks and changes
  only compact red pupil regions around confident eye detections, preserving highlights.
- **Save unprocessed-color copy** — the cropped, original-color copy keeps the plain filename
  and the processed version is written with an `_a` suffix when any color stage actually changed
  pixels. Both files get full metadata. If processing is off or makes no changes, only plain is
  written. XMP independently records actual enhancement, restoration, and red-eye correction.
- **Retain raw scans** (off) — stores every source PNM, including omitted backs, in `.raw/`.
- **Feed orientation / duplex** — face-up simplex captures and processes a physical back;
  face-up duplex captures back then photo. Face-down simplex captures the photo, and duplex
  captures photo then back. Pair numbering, `_b` names, resume parity, and thumbnail badges
  follow the selected direction.

### Metadata

JPEG and HEIC files get the true scan dpi (EXIF resolution, plus JFIF for JPEG), EXIF DateTime/DateTimeOriginal/
CreateDate set to the batch date (`1987:06:01 12:00:00` when only year/month are known),
camera model, topic as image description, and the same XMP block Epson's app writes
(`ff` namespace, including a `Backside` flag). The file's modification date is also set to
the photo date so batches sort correctly in Finder.

### Scanner power and recovery

USB scans start with a bounded FS-X/FIN communication check. Recovery filler is sent only when a
persistent marker shows that our own previous USB session was interrupted; scanner silence alone
never triggers it. Abnormal I/O endings record that marker, and a healthy check clears it.

**Scanner power & recovery** in Settings has explicit **Read settings**, **Apply changes**, and
**Confirm power cycle & reconnect** actions. Opening the panel or selecting timer values does not
write. Apply rereads live capabilities/current values, sends only changed timers once, requires
the scanner's acknowledgement, and verifies a fresh readback. Uncertain writes are never retried
automatically. Interrupted maintenance sessions block further scanner operations until the user
powers the scanner off and on and explicitly confirms recovery with exactly one FF-680W visible
at the original physical port. macOS can retain the same USB address across the scanner's soft
power cycle, so a changed address is not required.

FF-680W acceptance verified the interface-0 maintenance channel (`0x01`/`0x82`), a
read-only CAPA/RESA power-settings exchange, FIN cleanup, and the FS-X/FIN scan preflight. The
live reading was sleep 100 minutes (supported 1–120) and AC power-off 720 minutes (supported off,
30, 60, 120, 240, 480, 720). Power Apply remains covered by mocked exchanges only. Use the USB
controls with Epson software quit. An automatically powered-off scanner must be switched on with
its power button.

## Credits

- The auto-crop detector in `src-tauri/src/crop.rs` is a Rust port of the detector from
  [Feedshot](https://github.com/bearyjd/feedshot) (GPL-3.0-or-later) by bearyjd — hence this
  project's license. The FF-680W firmware command-gap quirk worked around here is also
  documented by the Feedshot project.

## License

Copyright © 2026 Robin Erd. Licensed under the **GNU General Public License, version 3 or later**
([GPL-3.0-or-later](LICENSE)). Third-party dependencies are permissively licensed
(MIT/Apache-2.0/BSD/Zlib); see `src-tauri/Cargo.toml` and `package.json`.