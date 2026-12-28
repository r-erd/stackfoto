# StackFoto — project documentation

A macOS app replacing Epson's FastFoto/Scan 2 software for the **Epson FF-680W** photo scanner.
Scope: full feature parity with Epson FastFoto, with a lighter, faster UI. Stack: **Tauri 2 +
Rust backend + Svelte 5 (Vite)** frontend.

Scanner hardware interaction requires care — see Safety below before any device interaction.

## Architecture

- Backend (`src-tauri/src/lib.rs`) shells out to **`scanimage`** (SANE epsonds backend,
  Homebrew at `/opt/homebrew/bin/scanimage`). Device name: `epsonds:libusb:BBB:DDD`
  (FF-680W, USB 0x04b8/0x016b). Discovery uses `rusb` descriptors (`scanner::discover()`)
  ONLY — StackFoto never runs `scanimage -L` (its 0.9 s SANE `eds_lock` timeout fails on a
  sleeping FF-680W and repeated `-L` polls leave sessions unclosed). `scanner_status`
  runs `scanner::wake` (`\x1cX` HELLO with 15 s budget and 3 ms IN→OUT gap, then `FIN`;
  never filler; skipped when recovery state or a fresh `scanner-unclean.json` is pending)
  and reports `device: None` plus `error` until wake succeeds, so the UI's 8 s poll retries
  wake automatically. Cached device name in `ScanState.device_cache` is only a fallback;
  `spawn_batch` prefers fresh USB discovery and always runs `scanner::preflight` before
  spawning `scanimage`.
- **SANE USB gap shim (macOS):** FF-680W firmware NAKs bulk OUT sent immediately after a
  bulk IN reply ("Error during device I/O", same quirk as Feedshot's LD_PRELOAD shim).
  `build.rs` compiles `src-tauri/src/usb_gap.c` into `target/usb-gap/libff680w_usb_gap.dylib`
  (and sets `STACKFOTO_USB_GAP_DYLIB` for dev/test builds); `bundle.macOS.files` places it
  in `StackFoto.app/Contents/Resources/`. `spawn_batch` passes it to `scanimage` via
  `DYLD_INSERT_LIBRARIES` (appended to any existing value). It uses `__DATA,__interpose`
  on `libusb_bulk_transfer`/`libusb_close`, applies a default 2 ms IN→OUT gap only to
  VID/PID `04b8:016b` (`FF680W_USB_GAP_US` overrides, 0 disables), and is verified against
  stub libusb dylibs (never link/run untested shims directly against hardware tests).
- Scan command shape (all values validated against the real device via `scanimage --help -d`):
  ```
  scanimage -d DEV --batch=<session>/<prefix>_%04d.pnm --batch-start=N --batch-print \
    --format=pnm --resolution=300|600 --mode=Color|Gray|Lineart -y <scan_length_mm> \
    [--source=ADF Duplex] [--adf-skew=yes]
  ```
  `-y` (`scan_length_mm`, default 250 mm, clamped 50–394) is critical: scanimage/epsonds
  otherwise defaults `BR_Y` to the 393.7 mm maximum and forces max area on source change,
  producing 5096×9283 px (~142 MB PNM/side at 600 dpi) for a 4×6 photo, padding rings to full
  window height, and re-sending all ESC/I parameters synchronously between pairs.
  with `LC_ALL=C` (English, parseable error messages). **Always PNM**: scanimage's PNG
  encoder (single-threaded zlib) sits on the feeder path and stalls it between sheets
  (~15 s/photo at 600 dpi duplex vs ~2 s with Epson). Raw PNM keeps the feeder at hardware
  speed; all compression happens in our pipeline. JPEGs also upgrade from scanimage's
  fixed q75 to our q90.
- **Parallel pipeline:** the stdout reader assigns page numbers and dispatches to a
  BOUNDED `sync_channel(8)` (caps unconverted PNM pile-up on disk); 2 worker threads run
  `process_page` concurrently. Pages can finish out of order — the frontend sorts the strip
  by page number. PNM intermediates are deleted after conversion by default; `retain_raw` moves
  every source PNM (including omitted backs) to `<session>/.raw/`. `back_mode="auto"` moves
  blank encoded backs to `_backs/`; `"always"` saves every `_b`; `"never"` omits encoded backs.
  **`scan-done` and `running=false` fire only AFTER all queued pages have been processed and
  their PNM intermediates deleted or retained** (workers signal exit via a Drop guard; channel
  closes on scanimage EOF). `scan-done.pages` counts `kept_pages`
  actually processed, while resume `start_page` math still uses raw `page_count`.
- **Output codecs:** JPEG (q90) and PNG use the `image` crate. HEIC (q90) uses macOS
  `/usr/bin/sips` from a quality-100 JPEG intermediate carrying our EXIF/XMP, then restores the
  complete XMP packet with `exiftool` and an embedded config for Epson's custom `ff` namespace
  (`sips` otherwise drops those fields). HEIC decoding for previews/edits goes through a temporary
  PNG via `sips`; manual rotation/crop re-encodes at q95 and carries forward HEIC metadata.
  Temp files are unique per worker and removed by a Drop guard. ExifTool is a runtime requirement
  for HEIC (`brew install exiftool`), searched in Homebrew/MacPorts locations.
- **Preview cache:** every processed page gets a 1600px JPEG at `<session>/.previews/<stem>.jpg`
  written from the already-decoded image (near-free). `preview_image` serves the cache when
  present (also downsampling it for thumbnails) and write-through caches on first use for older
  scans or original-color variants. `rotate_image` regenerates both original/enhanced caches.
  Image decode/encode, rotation, output statistics and archive listing run on blocking worker
  threads, never Tauri's UI thread. The frontend caches images by path+size and prefetches
  neighbors. Preview offers Original/Enhanced only when both files exist; manual rotation keeps
  both copies aligned.
  `output_stats` skips dot-folders, so the cache is never counted. Connection note: USB —
  Wi-Fi would be slower (tens of MB/s) and fixes nothing we have.
- **Page completion signal:** `--batch-print` makes scanimage print each filename to stdout
  when the file is complete. The reader thread runs the processing pipeline on each finished
  page, then emits `scan-page {page, path, thumb}` (320px JPEG data URL). Never poll the
  filesystem for page files — emitting on file-exists races the writer (broken thumbnails).
- stderr is collected and surfaced in `scan-done {pages, skipped, cancelled, error}` so
  jam / busy-device / empty-ADF failures are visible in the UI.
- Cancel = SIGINT first (lets scanimage stop the scanner cleanly), SIGKILL after 5 s fallback.
  A hard kill mid-command can wedge the FF-680W firmware (documented by the feedshot project).
- **Jam detection + resume:** when a batch ends cancelled or with error, `scan-done` carries
  `jam` (stderr matched "jam"/"cover open") and `can_resume`; the wait thread stores
  `ResumeInfo {session, prefix, start_page, settings}`. `resume_scan` respawns scanimage in
  the SAME session folder with `--batch-start=N`. Duplex resumes at the next pair boundary and
  rescans an unpaired side; simplex resumes at the next page. Resume state is in-memory only.
  Side parity on resumed runs uses a `base = start_page - 1` offset.
- **USB preflight and power:** `scanner.rs` uses `rusb`/Homebrew libusb for the FF-680W only
  (`0x04b8:0x016b`). Maintenance uses interface 0 with bulk OUT `0x01`/IN `0x82`; interface 1
  (`0x08`/`0x89`) is a different channel. Real CAPA replies can pad the status header by repeating
  `#---`. Before USB scans, FS X/FIN checks communication; bounded filler is allowed only when
  `scanner-unclean.json` matches our own interrupted address and is fresh. Power reads/writes use
  FS Z + CAPA/RESA/PARA, live capabilities, explicit Apply, `OK  ` acknowledgement and fresh RESA
  readback. `scanner-recovery.json` is persisted before maintenance I/O; interrupted sessions
  block reads/scans until the user confirms a power cycle and exactly one FF-680W is visible at
  the original physical port. macOS can retain bus/address and IOKit session across the soft power
  cycle, so do not require reenumeration. No automatic write retry. Protocol tests use fake
  transports; attended hardware acceptance passed for read-only power CAPA/RESA/FIN and scan
  preflight. PARA Apply has not been hardware-tested. A process-wide `USB_IO_LOCK` in
  `scanner.rs` serializes `wake`, `preflight` and power runs so overlapping status wakes
  never claim interface 0 concurrently with a scan or power operation.
- **Speed:** solved via PNM intermediates + worker pool (see above). Measured before the
  fix: ~15 s/photo at 600 dpi PNG duplex (feeder stalled on scanimage's zlib). After: the
  feeder runs at hardware speed; pipeline latency only trails on thumbnails.
- `running` is cleared in exactly one place (the wait thread).
- Settings (`ScanSettings`) use `#[serde(default)]` so older settings.json files keep parsing.
- Frontend: single `src/App.svelte` — header with archive stats (`output_stats` command:
  recursive image count + byte total of the output folder, refreshed on mount / scan-done /
  folder change), batch metadata panel (year/month/topic/camera), Scan/Stop, settings panel,
  live thumbnail strip with back/photo badges, optional large live-photo side panel (off by default,
  persisted as `stackfoto-live-panel` in localStorage; ignores back sides and refreshes after
  rotate/crop), preview modal (large view, original/enhanced toggle, rotate, reveal in Finder,
  crop review, arrow keys). Inline feather-style SVG icons only.
  Scanner presence is auto-polled every 8 s while not ready (each poll runs the non-filler USB
  wake via `scanner_status`) + manual "Check again".
  `scanner_status.running` restores Scan/Stop state on mount. Scan remains clickable without
  detection so the backend can retry/report busy errors; it is disabled only while checking.
  Scan-size presets map to `scan_length_mm`: safe 250 (default), 4×6 160, 5×7 190, full 394,
  plus a custom numeric length. Appearance has System (default)/Light/Dark choices, stored in
  localStorage independently of scanner settings; System follows live macOS theme changes.
  Month is an optional numeric 1–12 input (normalized to two digits); invalid months block
  scanning. Year → Tab → Month → Return starts the scan. Photos / Scan runs switch between the
  current or opened batch and folder cards for all runs under the output root. Run pages group
  plain/`_a` copies, prefer enhanced, retain `_b` backs, and load thumbnails progressively with
  two workers. `scan_runs` handles Epson's dated, seasonal, decade and topic/camera names.

## Processing pipeline (src-tauri/src/process.rs)

Every completed page passes `process_page` before its thumbnail is emitted:

- **Software auto-crop** (`src-tauri/src/crop.rs`, a Rust port of Feedshot's detector; no OpenCV
  dependency): analysis at ~75 dpi measures the blue-grey scanner background from 3–8 mm side
  bands, removes the long full-width white ADF tail (20 mm minimum, 8.5 mm dirt-gap tolerance),
  and builds RGB-distance masks at thresholds 40 then 20. A 3 mm morphological opening removes
  hairs/strips/specks; the largest 8-connected component supplies the photo bounding box. Print
  sizes are matched physically (expanded inch list incl. wallets/7×10/11×14, metric list incl.
  9×13, 10×13, 11×15, 13×18, A5, A4, A3; squares ≥50 mm; panoramas ratio ≥2.4 & long ≥230 mm)
  or, for scaled/unlisted sizes, by common print aspect ratio (15 print ratios incl. 4:3, 3:2,
  5:4, sqrt2, 16:9, 5×8/3×5/4×6.5 etc., ±2%, short side ≥55 mm). Ratio-only matches must not
  span ≥95% of the scanner frame width/height and must pass a border witness on every non-frame
  side: solid foreground just inside the proposed edge and background-like pixels just outside
  (tail boundary skipped). All four rotations of the small analysis image support every raw ADF
  orientation. Only plausible boxes are applied: unlike Feedshot, there is not yet a duplex
  back-side witness to repair an implausible sky-damaged box, so uncertain cases keep the full
  photo (or abstain into `no_crop` review). Already-tight images matching a common physical print
  size within 8 mm are skipped up front (physical-only, never ratio-alone, so full-window scans
  are not mistaken for already-cropped photos). Detection runs BEFORE auto-rotation (white tail
  position matters); the crop is then applied and auto-rotation analyzes the cropped photo,
  avoiding the large white ADF tail. Review rectangles for full-frame sources are transformed
  with the photo. Real-image archive validation (read-only HEIC originals): 30 full-window 600 dpi
  scans → 28 confident crops (all changed-vs-baseline boxes visually audited as tight/correct),
  2 smooth-sky cases safely abstain to `no_crop` review instead of partial crops; 200 clean
  already-cropped photos → 0 false re-crops. During a batch, orientation-independent aspect
  ratio more than 15% away from the median creates a persistent warning. Every enabled auto-crop
  that finds no confident rectangle also creates a `no_crop` warning instead of failing silently.
  Only warned pages retain lossless uncropped working copies under `.crop-review/` (both color
  variants when present). The preview offers Suggested/Automatic, Full scan and a draggable Custom
  rectangle; for an aspect-ratio warning the suggested crop is the largest centered box inside the
  current frame matching the batch's median ratio (same orientation), and Custom resizes with that
  ratio locked. Missed crops open directly in Custom mode and omit the unavailable Automatic
  choice. Applying a crop updates every saved variant and its previews, while Keep current / Keep
  full scan resolves the warning without re-encoding.
  Pending reviews must be resolved before rotation. Hardware `--adf-crp` does NOT work on this
  scanner (verified: full-page output) — do not re-enable it.
- **Back modes:** `back_mode="auto"` (default) uses `is_blank` (`mean>230 && dark_frac<0.02
  && edge48_frac<0.015` at 256px, tuned for Fujifilm branding) and moves blank backs to
  `<session>/_backs/`; `"always"` saves all backs; `"never"` omits encoded backs. All omitted
  backs still have raw PNM copies when `retain_raw` is on. Backs are never cropped, rotated,
  enhanced, restored, or red-eye corrected. `scan-done.skipped` counts auto/never omissions.
- **Feed orientation:** `feed_orientation="face-up"` (default) pairs odd back/even photo;
  `"face-down"` pairs odd photo/even back. Face-up simplex produces a physical `_b` back subject
  to `back_mode`; face-down simplex captures the photo side. Parity is shared by `_b` naming,
  thumbnails and resume handling.
- **Auto-rotate** (`rotate.rs`, photo sides only — backs are never rotated):
  - `auto_rotate` (default ON) + `auto_rotate_mode`: `"auto"` (default) or fixed CW degrees
    `"90" | "180" | "270"` (Stage 0 feed convention; `"270"` = top-edge-first like Epson).
  - `"auto"` runs on an 800px thumbnail of the decoded scan (all 4 CW rotations):
    - *Stage 1 face voting:* macOS Vision `VNDetectFaceRectanglesRequest` via `objc2-vision`
      (`VNDetectHorizonRequest` tested and dropped — its angle was identical at all 4 rotations).
      Score per candidate = `sum(conf * max(0,cos(roll))^2 * min(area*40, 1))` for faces with
      `conf >= 0.5`. Winner needs `>= 0.15` and `> 1.5x` runner-up, else fall through.
    - *Stage 2 luminance fallback:* top-third minus bottom-third mean luma (`lum_up`), picking
      best of `{0, 180}` vs best of `{90, 270}` with a small landscape prior (`+0.05`) and a
      clear margin (`0.15`); otherwise falls through.
    - *Stage 3 ONNX classifier:* only runs when Stages 1–2 abstain (a confident upright `0°`
      decision does not fall through). Compiled on aarch64 only — ort-sys ships no
      x86_64-apple-darwin ONNX Runtime prebuilds, so Intel builds abstain at Stage 3.
      Bundled int8 `tinylens/image-orientation-small`
      (Apache-2.0, `src-tauri/models/`, attribution in its README) via `ort`; input is the
      letterboxed 224×224 RGB image in `[0,1]` (gray-128 pad, Catmull-Rom resize), normalized
      internally by the model. Model probabilities are for CW-rotated classes `[0,90,180,270]`
      and are remapped to CW corrections `[0,270,180,90]`; applies only when top confidence
      ≥0.90 and >1.5× runner-up, otherwise abstains (`0°`). Session is lazily built once and
      serialized behind a mutex; model failure degrades gracefully to `0°`.
  - Rotation analyzes the cropped photo when auto-crop found bounds (full page otherwise) and
    rotates pixels once before the optional `keep_original` plain encode, so all saved copies are
    upright on disk; EXIF `Orientation` is explicitly written
    as `1` (XMP `tiff:Orientation` was already `"1"`). Cost ~110 ms/photo single-threaded on
    the worker pool (off the scanner path).
  - Benchmarked on 500 random Epson archive scans (~110 ms/photo): ~53% rotated with visually
    spot-checked true precision ~95% (most disagreements with Epson's EXIF tag were cases where
    Epson's own auto-rotate tag was wrong and ours upright); the rest abstain at 0°.
    Re-run with `FFL_BENCH_LIST=/tmp/list.txt cargo test --release --lib bench_archive_sample -- --ignored --nocapture`
    where each line of list.txt is `<image_path>\t<expected_cw_deg>`.
  - Stage 3 archive audit: 300 random HEIC scans; Stage 1+2 decided 107, abstained on 193;
    Stage 3 at ≥0.90 added 74 rotations and all 74 were contact-sheet visually audited upright
    (Epson EXIF tags in the archive are too noisy to use as ground truth). Re-run with
    `FFL_STAGE3_BENCH_LIST=/tmp/stage3_bench.txt cargo test --release --lib bench_stage3_archive -- --ignored --nocapture`.
- **Auto-enhance** (`enhance`): anchored gamma 0.86 tone curve lifts SANE's crushed midtones
  while keeping 0/255 fixed. A shared per-pixel factor from mapped/original luma preserves
  channel ratios (no hue shift). Returns `None` on flat/no-op input; only a real pixel change
  produces a separate `_a` copy and `ff:AutoEnhancement="True"`.
- **Advanced color restoration** (`restore.rs`, default OFF): exact per-channel histograms with
  0.5% tail clips, common contrast capped at 2×, and channel balancing only when provisional
  neutrals provide cast evidence (chroma >=10). Single-tone/monochrome and dominant-hue safeguards,
  frame exclusion, capped channel imbalance, and saturation recovery up to 1.15×. Returns `None`
  when pixels do not change; XMP `ColorRestoration` records actual application.
- **Red-eye correction** (`red_eye.rs`, default OFF, experimental): macOS Vision
  `VNDetectFaceLandmarksRequest` on upright photos, confidence >=0.9 and interocular distance
  >=2 mm. Strict red seed + connected pupil growth, size/aspect/fill/edge/ring-contrast checks,
  highlight preservation and feathered neutral-dark-gray correction. Only real pixel changes
  produce an output and XMP `RedEyeCorrection="True"`.
- **Metadata** (JPEG and HEIC), verified identical in shape to Epson's output via exiftool:
  - JFIF APP0 density patched to the true dpi (scanimage writes none) before HEIC conversion;
  - EXIF: X/YResolution + ResolutionUnit, DateTime, DateTimeOriginal, DateTimeDigitized
    (= exiftool's "Create Date"; kamadak-exif has NO `Tag::CreateDate`), ImageDescription =
    topic, Model = camera, Software = "StackFoto". Date format matches Epson exactly:
    `<year>:<month|01>:01 12:00:00`.
  - XMP packet mimicking Epson's (`ff` namespace `http://fastfoto.com/1.0/`):
    Backside/AutoEnhancement/ColorRestoration/RedEyeCorrection + xmp:CreateDate.
  - EXIF built with the kamadak-exif Writer — depend on crates.io **`kamadak-exif`** (lib
    name `exif`); the crates.io `exif` name is a different, ancient libexif binding.
  - File mtime is also set to the photo date (`filetime` crate) — Epson does NOT do this;
    it's a deliberate improvement for Finder sorting.
  - Remaining delta: image crate encodes YCbCr 4:4:4, Epson uses 4:2:0 (ours is larger but
    higher quality); Epson tags rotation via EXIF Orientation instead of rotating pixels
    (see roadmap for the auto-rotation design).
- De-skew uses hardware `--adf-skew=yes` (default on).

## FF-680W facts (verified on the real device)

- `--mode Lineart|Gray|Color` (NOT "Binary"); `--resolution 50|75|100|150|200|240|300|360|400|600`
  (1200 does not exist — hardware max is 600 dpi).
- `--source ADF Front|ADF Duplex`; geometry up to 215.9×393.7 mm.
- **Sides:** photos are loaded face-up per the scanner's label. Simplex `ADF Front` then
  captures the **physical back** of the photo (proven by a real scan — Fujifilm paper
  branding). With face-up loading the image side is only reachable via `--source ADF Duplex`,
  where each photo yields a pair: **odd page = physical back, even page = photo side**. Hence
  `both_sides` defaults to ON. Face-down reverses both the simplex side and duplex pair parity.
- USB firmware quirk (documented by feedshot): the FF-680W ignores a command sent
  back-to-back with the previous reply; can present as hung scans. Power-cycle fixes it.
- The scanner drops off the USB bus when idle/asleep — `scanimage -L` showing nothing does
  not necessarily mean a problem.

## Batch metadata and file layout (mirrors Epson FastFoto's output)

Reference corpus: the user's real Epson archive in `~/Pictures/FastFoto/` (22 batch folders,
~1900 files) — our output follows the same conventions:

- Default output root is `~/Pictures/FastFoto`, matching Epson so both apps deliver together;
  `load_settings` migrates only the exact old `~/Pictures/FastFotoLite` default. Session folder
  per Scan press (= one "camera roll"): `<year>_<MonthName>[_<topic>][_<camera>]`,
  e.g. `2021_August` or `2019_February_Holiday_Camera` (English month
  names, underscore-joined, case-preserving slug). Falls back to `YYYY-MM-DD_HHMMSS` when no
  metadata is entered. Same-name batches get `-2`, `-3` suffixes.
- Files: `<foldername>_NNNN.jpg`; back sides get `_b` suffix (`rename_to_back` BEFORE the
  pipeline runs, so `_backs/` rejects carry the suffix too). Pipeline order: crop detection on the
  raw ADF image → auto-crop → auto-rotate (on the cropped photo) → optional `keep_original` plain encode → auto-enhance →
  advanced color restoration → red-eye → processed encode. UI label for `keep_original` is
  "Save unprocessed-color copy".
  Crop/rotate/enhance default ON; advanced restoration, red-eye and `retain_raw` default OFF.
  With `keep_original` and any actual color processing, BOTH copies get the same auto-rotate +
  auto-crop: the plain filename has original colors and all processing flags False; `<stem>_a`
  has the processed pixels and independently accurate XMP flags. If no color stage changes pixels,
  `keep_original` produces a SINGLE file under the plain name (avoids an identical `_a`).
  UI labels for other Processing keys: `auto_crop` = "Auto-crop photo edges", `auto_rotate`
  = "Auto-rotate upright", `auto_enhance` = "Auto-enhance colors".
  Backs stay single-file (`_b`). Thumbnails/preview point at the processed file; the
  plain copy also gets full metadata treatment (JFIF dpi, EXIF, XMP).
- A `metadata.json` sidecar is written per session; `%` is stripped from prefixes (printf
  safety).

## How to run

```
cd <repo-root>
npx tauri dev          # dev window (vite on :5173, cargo run debug)
npx tauri build        # release: .app + .dmg in src-tauri/target/release/bundle/
                       # (a "tauri" npm script exists for tauri-action/CI; locally npx works too)
cargo test --lib       # processing + mocked USB protocol tests (no scanner access)
cd src-tauri && cargo check
```

## Safety (CRITICAL)

- Only standard documented scanimage options and the explicitly
  user-requested USB power timers. No firmware writes or other configuration writes. Worst-case
  software failure = hung scan; power-cycle fixes it. Power Apply is explicit, bounded and
  readback-verified; never automatically retry an uncertain write. Development tests must use
  mocked USB transport unless the user explicitly asks for attended hardware verification.
- NEVER kill Epson processes, and never touch the scanner while the user is scanning with
  Epson software. Epson FastFoto.app claims the USB device exclusively — the user quits it
  when they want to test with this app.
- Epson software lives under `/Applications/Epson Software/`; an Epson Scanner Monitor
  LaunchAgent exists — leave both alone unless the user asks.

## Known gaps / roadmap

- **Auto-rotation** — implemented (Stage 0 fixed feed modes + Stage 1 Vision face-roll voting +
  Stage 2 luminance fallback + Stage 3 bundled int8 ONNX 4-way classifier via `ort`, rotating
  pixels once with EXIF `Orientation=1`; see Processing pipeline). The model file and Apache-2.0
  attribution live in `src-tauri/models/`. Stage 3 is target-gated to aarch64 (Cargo target
  dependency + `cfg` in `rotate.rs`): ort-sys ships no x86_64-apple-darwin ONNX Runtime, so
  Intel builds abstain at Stage 3 and decide with Stages 0–2 + manual rotate. Manual rotate
  remains in the preview modal.
- Advanced guarded color restoration (experimental) and landmark-based red-eye correction
  (beta / untested) are implemented, both optional/off by default.
  Tune them further on real faded prints and true red-eye samples.
- USB read-only power settings, FIN cleanup, and scan preflight passed FF-680W hardware
  acceptance. Power Apply remains mock-tested only; do not write timers during routine testing.
- Blank-back vs handwritten-back separation is tuned on one branding sample; re-tune when a
  real handwriting sample exists.
