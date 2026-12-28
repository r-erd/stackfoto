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

## Related projects

- **[time_fixer](https://github.com/r-erd/time-fixer)** — companion CLI for already scanned
  FastFoto batches: reads the dates written or stamped on photo backs with local OCR, lets you
  review the proposals, then updates EXIF timestamps and sorts each photo group into canonical
  `YYYY_Month` folders.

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
  optional guarded **advanced color restoration** (experimental), and optional landmark-based
  **red-eye correction** (beta / untested)
- **Unprocessed-color copies kept** — the plain and `_a` files share crop/orientation and full
  metadata. Optional raw retention stores every original PNM in a hidden `.raw/` folder
- USB scanner preflight/recovery plus explicit Read/Apply controls for the live sleep and AC
  power-off timers, with capability validation and readback verification
- Photo and **scan-run folder views**; open any run to browse its pages with cached thumbnails
- **Automatic uprightness** — photos are straightened without manual work: a fixed feed
  convention, macOS Vision face-roll voting and a luminance check decide most pages; a bundled
  int8 ONNX classifier (Apple Silicon builds) handles the rest, but only when both earlier
  stages abstain and confidence is ≥ 90 % (audited upright on a 300-scan archive sample)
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

Produces `StackFoto.app` and a `.dmg` under `src-tauri/target/release/bundle/`. The first build
needs network access (Apple Silicon builds download and statically link ONNX Runtime for the
rotation classifier) and a C compiler for the bundled USB shim — both standard with the Xcode
Command Line Tools. The builds are currently unsigned, so macOS will ask for confirmation on
first open (right-click → Open, or `xattr -dr com.apple.quarantine <app>`).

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

A small C shim (`src-tauri/src/usb_gap.c`, compiled by `build.rs`, bundled with the app) works
around an FF-680W firmware quirk — the scanner NAKs bulk-OUT data sent immediately after a
bulk-IN reply — by inserting a 2 ms gap into libusb bulk transfers for this device (override
with `FF680W_USB_GAP_US`); it is injected into `scanimage` via `DYLD_INSERT_LIBRARIES`. Device
discovery reads USB descriptors directly (`rusb`) instead of `scanimage -L`, which fails
against a sleeping scanner.

### What the processing options actually do

Every finished page goes through a small pipeline (`src-tauri/src/process.rs`) before its
thumbnail appears:

- **Auto-crop** — runs on a ~75-dpi analysis copy: the white ADF tail is cut off, the scanner
  bed colour is measured from the side bands, and an RGB-distance mask plus a 3 mm morphological
  opening yields the largest connected component as the photo box — gated by print-size and
  aspect-ratio plausibility, and tried in all four feed rotations. Already-tight photos stay
  untouched; uncertain cases become review warnings instead of a guess. Details below.
- **De-skew** — a hardware feature of the FF-680W (`--adf-skew`), done inside the scanner.
- **Auto-rotation** — pixels are rotated once so EXIF `Orientation` stays 1: Stage 0 maps the
  fixed feed convention, Stage 1 votes with macOS Vision face landmarks, Stage 2 compares
  top-vs-bottom luminance, and Stage 3 (bundled int8 ONNX 4-way classifier via `ort`,
  telemetry disabled) runs only when Stages 1–2 abstain and the top probability is ≥ 0.90.
  Model and Apache-2.0 attribution live in `src-tauri/models/`. Stage 3 is compiled on Apple
  Silicon only — `ort` has no Intel-Mac ONNX Runtime binaries, so Intel builds decide with
  Stages 0–2 plus manual rotation.
- **Auto-enhance** — an anchored gamma curve lifts midtones while keeping black and white
  fixed. One shared factor is applied to all three color channels of each pixel, preserving
  hues. Flat/no-op images do not get a duplicate `_a` or a false enhancement XMP flag.
- **Back sides** — Auto downscales each back to 256 px grayscale and measures it: if it is
  almost white on average, has under 2% dark pixels, and under 1.5% strong edges, it counts as
  blank and is moved to `_backs/`. Always retains every encoded back. Never writes no encoded
  back. Backs are never cropped, rotated, enhanced, restored, or red-eye corrected.
- **Advanced color restoration** (off, experimental) — clips 0.5% histogram tails, caps contrast gain, and
  balances channels only when neutral pixels show cast evidence. Monochrome and dominant-color
  scenes retain their tone; saturation recovery is capped at 1.15×.
- **Red-eye correction** (off, beta / untested) — uses macOS Vision face landmarks and changes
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

### Auto-crop, technically

Pure Rust (`src-tauri/src/crop.rs`) — a port of the Feedshot detector, without OpenCV or any
model. All geometry is in millimetres, computed on a downscaled analysis copy of the scan
(~75 dpi) and applied to the full-resolution image:

1. **Skip already-tight photos.** If the scan dimensions match a common print size within 8 mm,
   there is nothing to crop.
2. **Cut the white ADF tail.** The feeder sometimes scans past the photo and leaves a long white
   strip. Rows that are ≥98 % near-white (luma ≥ 250) are merged across gaps of ≤8.5 mm — so
   dirt or a print edge cannot split the run — and the last run of ≥20 mm is removed from
   consideration.
3. **Measure the scanner bed.** Pixels from 3–8 mm bands at both image sides are filtered against
   a blue-grey bed prior; the per-channel median of ≥200 matching samples becomes the background
   colour.
4. **Mask the photo.** Each pixel's RGB distance from the background colour is thresholded at 40,
   then retried at 20 for photos with pale edges (e.g. sky meeting white). A 3 mm morphological
   opening removes hairs, dust and specks.
5. **Largest blob wins.** The largest 8-connected component of the cleaned mask is the photo's
   bounding box. Detection also runs on the 90°/180°/270° rotations of the analysis image, so it
   works no matter how the sheet was fed.
6. **Plausibility gates.** The box must be ≥25 mm per side and either match a common print size
   (within 5 mm — 15 inch and 10 metric formats, plus squares and panoramas) or a standard photo
   aspect ratio (3:2, 4:3, 5:7, √2 A-series, 16:9, …). Ratio-only matches additionally require a
   solid border band just outside the box and must not span ≥95 % of the frame. A full-frame
   result counts as "no crop".

Uncertain cases never fail silently: they surface as review warnings, and the lossless uncropped
copy is kept in `.crop-review/` until you decide. Pages whose aspect ratio deviates from the
batch median are offered a suggested crop trimmed to the batch's common ratio — pre-selected
and ratio-locked while you resize in the review dialog. Detection runs before auto-rotation, and
rotation then analyses the cropped photo — so the white tail can never confuse face detection.
Verified on a 33-photo regression batch: every full-window scan crops completely, and none of
the 34 already-tight Epson photos across ten albums crops again.

### Color restoration, technically

Also pure Rust (`src-tauri/src/restore.rs`) — **experimental**, off by default, and deliberately
conservative: it removes genuine colour casts from faded prints without ever making colours
vivid. It runs after auto-enhance, on the enhanced image, and never on back sides:

1. **Photo area only.** Near-black or near-white frame rows/columns (≥95 % of a line) are
   excluded from every measurement and from the correction itself.
2. **Tail-clipped statistics.** Per channel, the 0.5th–99.5th percentile range and the median are
   computed, so a single dust speck or bright highlight cannot dominate the stretch.
3. **Monochrome protection.** The interior is sampled (up to ~250 k pixels) in CIE Lab. If the
   scene is effectively single-tone — mean chroma below 3, or colours clustered tightly around
   one hue — only a luminance stretch is applied, so sepia prints and sky-dominated scenes keep
   their tone.
4. **Cast evidence.** A hypothetical channel balance is applied to the sample; pixels that turn
   neutral under it are checked for residual a*/b* chroma. If fewer than 2 % of the sample
   qualifies, or the residual cast is weak, the colours are left alone.
5. **Bounded correction.**
   - *Weak or no evidence:* one hue-preserving luminance move — the same gain/offset delta on
     every channel — with the gain capped at 2× relative to the median, so faded prints lift
     without blowing out.
   - *Strong evidence:* per-channel affine curves pull each channel's clipped range toward a
     common reference, with black-point shifts and per-channel gains capped so no single channel
     is over-stretched.
6. **Gentle saturation recovery.** If the result's mean chroma falls below 10 (Lab), a*/b* is
   boosted by at most 1.15×.
7. **No-op guard.** If the output is byte-identical to the input, no `_a` copy is written and no
   XMP flag is set — only real pixel changes are exported.

Status: experimental — not yet tuned against a broad sample of genuinely faded prints. Issues
and sample scans are welcome.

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

While idle, status polling wakes a sleeping FF-680W over USB with a short HELLO handshake
(never recovery filler), so a napping scanner reconnects by itself.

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
(MIT/Apache-2.0/BSD/Zlib), including `ort`/ONNX Runtime (MIT OR Apache-2.0 / MIT) and the
bundled `tinylens/image-orientation-small` int8 rotation model (Apache-2.0 — license text,
source revision and SHA-256 in [`src-tauri/models/`](src-tauri/models/)). A consolidated
`THIRD-PARTY-LICENSES.md` ships inside the app bundle and can be regenerated with
`scripts/generate-third-party-licenses.py`.