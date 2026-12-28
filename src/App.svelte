<script>
  import { onMount } from 'svelte';
  import { invoke } from '@tauri-apps/api/core';
  import { listen } from '@tauri-apps/api/event';
  import { open } from '@tauri-apps/plugin-dialog';

  let settings = $state({
    output_dir: '',
    dpi: 300,
    color_mode: 'color',
    prefix: 'scan',
    format: 'jpeg',
    both_sides: true,
    auto_crop: true,
    deskew: true,
    auto_enhance: true,
    auto_rotate: true,
    auto_rotate_mode: 'auto',
    scan_length_mm: 250,
    skip_blank_backs: true,
    back_mode: 'auto',
    feed_orientation: 'face-up',
    retain_raw: false,
    red_eye: false,
    advanced_color_restoration: false,
    keep_original: true,
    year: '',
    month: '',
    topic: '',
    camera: '',
  });
  let pages = $state([]); // {page, path, thumb}
  let scanning = $state(false);
  let status = $state('');
  let statusErr = $state(false);
  let available = $state(false);
  let checking = $state(false);
  let showSettings = $state(false);
  let showMeta = $state(false);
  let canResume = $state(false);
  let previewIdx = $state(null);
  let previewUrl = $state('');
  let previewPath = $state('');
  let previewVariants = $state({ original: null, enhanced: null });
  let previewBusy = $state(false);
  let previewRequest = 0;
  let livePanel = $state(localStorage.getItem('stackfoto-live-panel') === 'true');
  let livePage = $state(null);
  let liveUrl = $state('');
  let liveRequest = 0;
  let cropReview = $state(null);
  let cropDraft = $state(null);
  let cropMode = $state('auto');
  let cropSuggestion = $state(null);
  let cropBusy = $state(false);
  let cropStage = $state(null);
  let cropDrag = null;
  let cropWarningCount = $derived(pages.filter((page) => page.crop_warning).length);
  let viewMode = $state('photos');
  let selectedRun = $state(null);
  let runs = $state([]);
  let runCovers = $state({});
  let runsBusy = $state(false);
  let runRequest = 0;
  let pagesRequest = 0;
  let stats = $state({ photos: 0, bytes: 0 });
  let power = $state(null);
  let powerDraft = $state({ sleep_minutes: 0, power_off_minutes: 0 });
  let powerBusy = $state(false);
  const savedTheme = localStorage.getItem('stackfoto-theme');
  const initialTheme = ['system', 'light', 'dark'].includes(savedTheme) ? savedTheme : 'system';
  let theme = $state(initialTheme);
  applyTheme(initialTheme);

  const monthNames = ['January','February','March','April','May','June','July','August','September','October','November','December'];

  const ext = $derived(settings.format === 'jpeg' ? 'jpg' : settings.format === 'heic' ? 'heic' : 'png');
  let outputSummary = $derived.by(() => {
    const how = [
      settings.auto_crop ? 'cropped' : 'uncropped',
      settings.auto_rotate && settings.auto_rotate_mode === 'auto' ? 'auto-rotated' : settings.auto_rotate ? `rotated ${settings.auto_rotate_mode}° CW` : 'as scanned',
    ].join(', ');
    const effects = [settings.auto_enhance && 'enhanced', settings.advanced_color_restoration && 'color-restored', settings.red_eye && 'red-eye corrected'].filter(Boolean).join(', ');
    const processed = effects || 'original colors';
    const copies = settings.keep_original && effects
      ? `name.${ext} (unprocessed colors) + name_a.${ext} (${processed})`
      : `name.${ext} (${processed})`;
    const raw = settings.retain_raw ? ' Raw PNM pages are retained in .raw/.' : '';
    return `Each photo saves ${settings.keep_original && effects ? 'two' : 'one'} ${how} file${settings.keep_original && effects ? 's' : ''}: ${copies}.${raw}`;
  });

  let metaSummary = $derived(
    [
      settings.year,
      settings.month ? monthNames[+settings.month - 1] : '',
      settings.topic,
      settings.camera,
    ]
      .filter(Boolean)
      .join(' · ') || 'Batch details — date, topic, camera'
  );
  let monthValid = $derived(validMonth(settings.month));

  function applyTheme(value) {
    const resolved = value === 'system'
      ? (window.matchMedia('(prefers-color-scheme: dark)').matches ? 'dark' : 'light')
      : value;
    document.documentElement.dataset.theme = resolved;
  }

  function chooseTheme(value) {
    theme = value;
    localStorage.setItem('stackfoto-theme', value);
    applyTheme(value);
  }

  function validMonth(value) {
    const month = String(value ?? '').trim();
    return month === '' || /^(0?[1-9]|1[0-2])$/.test(month);
  }

  function normalizeMonth() {
    if (settings.month) settings.month = String(Number(settings.month)).padStart(2, '0');
  }

  function onMonthKey(event) {
    if (event.key !== 'Enter') return;
    event.preventDefault();
    scan();
  }

  async function refreshStats() {
    if (!settings.output_dir) return;
    try {
      stats = await invoke('output_stats', { outputDir: settings.output_dir });
    } catch {
      /* folder may not exist yet */
    }
  }

  function fmtBytes(b) {
    if (b >= 1e9) return `${(b / 1e9).toFixed(1)} GB`;
    if (b >= 1e6) return `${(b / 1e6).toFixed(0)} MB`;
    return `${(b / 1e3).toFixed(0)} KB`;
  }

  async function recheck() {
    if (checking || scanning) return;
    checking = true;
    try {
      const s = await invoke('scanner_status');
      available = !!s.device;
      scanning = !!s.running;
      if (scanning) setStatus('Scan in progress…', false);
      else if (!s.scanimage) setStatus('scanimage not found — run: brew install sane-backends', true);
      else if (!s.device && s.error) setStatus(s.error, true);
      else if (!s.device) setStatus('FF-680W not found — connect it and switch it on, or press Scan to retry', true);
      else setStatus(`Scanner ready: ${s.device}`, false);
    } catch (err) {
      setStatus(String(err), true);
    } finally {
      checking = false;
    }
  }

  onMount(async () => {
    const themeMedia = window.matchMedia('(prefers-color-scheme: dark)');
    const onSystemTheme = () => {
      if (theme === 'system') applyTheme(theme);
    };
    themeMedia.addEventListener('change', onSystemTheme);
    settings = await invoke('load_settings');
    await recheck();
    await refreshStats();
    // auto-detect the scanner being connected/awoken while the app is open
    const poll = setInterval(() => {
      if (!available && !scanning) recheck();
    }, 8000);

    await listen('scan-page', (e) => {
      const p = e.payload;
      // workers finish out of order; keep the strip sorted by page number
      pages = [...pages, p].sort((a, b) => a.page - b.page);
      if (sideBadge(p) === 'photo') showLivePage(p);
      setStatus(`Scanned ${pages.length} page${pages.length > 1 ? 's' : ''}…`, false);
    });
    await listen('scan-done', (e) => {
      scanning = false;
      refreshStats();
      if (viewMode === 'runs') loadRuns();
      const { pages: n, skipped, cancelled, error, jam, can_resume } = e.payload;
      canResume = can_resume && n > 0;
      if (n > 0 && settings.topic) {
        settings.topic = '';
        invoke('save_settings', { settings }).catch((err) => setStatus(`Could not save the cleared topic: ${String(err)}`, true));
      }
      const skipNote = skipped ? ` — ${skipped} back${skipped > 1 ? 's' : ''} ${settings.back_mode === 'never' ? 'omitted' : 'moved to _backs/'}` : '';
      const reviewNote = cropWarningCount ? ` — ${cropWarningCount} crop${cropWarningCount > 1 ? 's' : ''} to review` : '';
      if (cancelled) setStatus(`Cancelled — ${n} page${n === 1 ? '' : 's'} saved${skipNote}${reviewNote}`, false);
      else if (error && n === 0) setStatus(error, true);
      else if (error && jam) setStatus(`Paper jam — ${n} page${n === 1 ? '' : 's'} saved. Clear the jam, then:`, true);
      else if (error) setStatus(`Done — ${n} pages saved${reviewNote}, but scanner reported: ${error}`, true);
      else setStatus(n > 0 ? `Done — ${n} page${n > 1 ? 's' : ''} saved${skipNote}${reviewNote}` : 'Scan finished — no pages captured', false);
    });

    return () => {
      clearInterval(poll);
      themeMedia.removeEventListener('change', onSystemTheme);
    };
  });

  function setStatus(msg, isErr) {
    status = msg;
    statusErr = isErr;
  }

  async function scan() {
    if (scanning || checking) return;
    if (!monthValid) {
      showMeta = true;
      setStatus('Month must be a whole number from 1 to 12, or left empty.', true);
      return;
    }
    normalizeMonth();
    pages = [];
    pagesRequest += 1;
    liveRequest += 1;
    livePage = null;
    liveUrl = '';
    selectedRun = null;
    viewMode = 'photos';
    canResume = false;
    setStatus('Starting scanner…', false);
    scanning = true;
    let started = false;
    try {
      await invoke('save_settings', { settings });
      await invoke('start_scan', { settings });
      started = true;
      setStatus('Feeding…', false);
    } catch (err) {
      setStatus(String(err), true);
    } finally {
      if (!started) scanning = false;
    }
  }

  async function resume() {
    if (scanning || !canResume) return;
    canResume = false;
    setStatus('Resuming batch…', false);
    scanning = true;
    try {
      await invoke('resume_scan');
      setStatus('Feeding…', false);
    } catch (err) {
      scanning = false;
      setStatus(String(err), true);
    }
  }

  async function cancel() {
    await invoke('cancel_scan');
    setStatus('Stopping…', false);
  }

  async function pickDir() {
    const dir = await open({ directory: true });
    if (dir) {
      settings.output_dir = dir;
      selectedRun = null;
      pages = [];
      refreshStats();
      if (viewMode === 'runs') loadRuns();
    }
  }

  async function reveal(path) {
    await invoke('reveal_in_finder', { path });
  }

  async function loadRuns() {
    if (!settings.output_dir) {
      runs = [];
      return;
    }
    const request = ++runRequest;
    runsBusy = true;
    try {
      const result = await invoke('scan_runs', { outputDir: settings.output_dir });
      if (request !== runRequest) return;
      runs = result;
      runCovers = {};
      loadRunCovers(result, request);
    } catch (err) {
      if (request === runRequest) setStatus(String(err), true);
    } finally {
      if (request === runRequest) runsBusy = false;
    }
  }

  async function loadRunCovers(list, request) {
    let next = 0;
    await Promise.all([0, 1].map(async () => {
      while (next < list.length && request === runRequest) {
        const run = list[next++];
        if (!run.cover) continue;
        try {
          const url = await fetchPreview(run.cover, 320);
          if (request === runRequest) runCovers = { ...runCovers, [run.path]: url };
        } catch {
          // Keep the folder placeholder when a cover cannot be decoded.
        }
      }
    }));
  }

  async function showRuns() {
    if (scanning) return;
    viewMode = 'runs';
    await loadRuns();
  }

  async function openRun(run) {
    if (scanning) return;
    const request = ++pagesRequest;
    selectedRun = run;
    viewMode = 'photos';
    pages = [];
    try {
      const result = await invoke('scan_run_pages', { path: run.path });
      if (request !== pagesRequest) return;
      pages = result;
      loadPageThumbs(result, request);
    } catch (err) {
      if (request === pagesRequest) setStatus(String(err), true);
    }
  }

  async function loadPageThumbs(loaded, request) {
    let next = 0;
    await Promise.all([0, 1].map(async () => {
      while (next < loaded.length && request === pagesRequest) {
        const page = loaded[next++];
        try {
          const thumb = await fetchPreview(page.path, 320);
          if (request !== pagesRequest) return;
          pages = pages.map((p) => p.path === page.path ? { ...p, thumb } : p);
        } catch {
          // The page number remains visible if its thumbnail cannot be loaded.
        }
      }
    }));
  }

  function timerValues(capability) {
    if (!capability) return [];
    if (capability.values.length) return capability.values;
    if (capability.minimum === null || capability.maximum === null) return [];
    return Array.from({ length: capability.maximum - capability.minimum + 1 }, (_, i) => capability.minimum + i);
  }

  function setPowerSnapshot(snapshot) {
    power = snapshot;
    powerDraft = {
      sleep_minutes: snapshot.sleep_minutes ?? 0,
      power_off_minutes: snapshot.power_off_minutes ?? 0,
    };
  }

  async function readPower() {
    if (powerBusy || scanning || checking) return;
    powerBusy = true;
    try {
      setPowerSnapshot(await invoke('read_power_settings'));
      setStatus('Scanner power settings read from USB.', false);
    } catch (err) {
      power = null;
      setStatus(String(err), true);
    } finally {
      powerBusy = false;
    }
  }

  async function applyPower() {
    if (powerBusy || scanning || checking || !power) return;
    powerBusy = true;
    try {
      setPowerSnapshot(await invoke('apply_power_settings', { changes: powerDraft }));
      setStatus('Scanner power settings applied and verified.', false);
    } catch (err) {
      power = null;
      setStatus(String(err), true);
    } finally {
      powerBusy = false;
    }
  }

  async function checkReconnection() {
    if (powerBusy || scanning || checking) return;
    powerBusy = true;
    try {
      setStatus(await invoke('check_usb_reconnection'), false);
    } catch (err) {
      setStatus(String(err), true);
    } finally {
      powerBusy = false;
    }
  }

  const previewCache = new Map();

  async function fetchPreview(path, maxPx = 1600) {
    const key = `${maxPx}:${path}`;
    if (previewCache.has(key)) return previewCache.get(key);
    const url = await invoke('preview_image', { path, maxPx });
    if (previewCache.size > 48) previewCache.delete(previewCache.keys().next().value);
    previewCache.set(key, url);
    return url;
  }

  async function showLivePage(page) {
    livePage = page;
    liveUrl = page.thumb || '';
    const request = ++liveRequest;
    if (!livePanel) return;
    try {
      const url = await fetchPreview(page.path);
      if (request === liveRequest && livePanel) liveUrl = url;
    } catch {
    }
  }

  function toggleLivePanel() {
    livePanel = !livePanel;
    localStorage.setItem('stackfoto-live-panel', String(livePanel));
    liveRequest += 1;
    if (!livePanel) return;
    const latest = [...pages].reverse().find((page) => sideBadge(page) === 'photo');
    if (latest) showLivePage(latest);
    else {
      livePage = null;
      liveUrl = '';
    }
  }

  function clearPreviewCache(path) {
    for (const key of previewCache.keys()) {
      if (key.endsWith(`:${path}`)) previewCache.delete(key);
    }
  }

  async function openPreview(i) {
    if (previewBusy) return;
    const request = ++previewRequest;
    previewIdx = i;
    previewUrl = '';
    previewPath = pages[i].path;
    previewVariants = { original: null, enhanced: null };
    cropReview = null;
    cropDraft = null;
    cropSuggestion = null;
    cropDrag = null;
    cropMode = 'auto';
    try {
      const variants = await invoke('image_variants', { path: pages[i].path });
      if (request !== previewRequest) return;
      previewVariants = variants;
      previewPath = variants.enhanced || variants.original || pages[i].path;
      const url = await fetchPreview(previewPath);
      if (request !== previewRequest) return;
      previewUrl = url;
      for (const j of [i - 1, i + 1]) {
        if (j >= 0 && j < pages.length) fetchPreview(pages[j].path).catch(() => {});
      }
      if (pages[i].crop_warning) {
        const review = await invoke('crop_review', { path: pages[i].path });
        if (request !== previewRequest) return;
        cropReview = review;
        cropSuggestion = review.suggested_crop || null;
        cropMode = review.warning.reason === 'no_crop' ? 'custom' : 'auto';
        cropDraft = { ...(review.suggested_crop || review.crop) };
      }
    } catch (err) {
      if (request !== previewRequest) return;
      setStatus(String(err), true);
      previewIdx = null;
    }
  }

  async function selectVariant(kind) {
    const path = previewVariants[kind];
    if (!path || path === previewPath || previewBusy || cropReview) return;
    const request = ++previewRequest;
    previewPath = path;
    previewUrl = '';
    try {
      const url = await fetchPreview(path);
      if (request === previewRequest) previewUrl = url;
    } catch (err) {
      if (request === previewRequest) setStatus(String(err), true);
    }
  }

  function closePreview() {
    previewRequest += 1;
    previewIdx = null;
    previewUrl = '';
    cropReview = null;
    cropDraft = null;
    cropSuggestion = null;
    cropDrag = null;
  }

  async function rotate(clockwise) {
    if (previewIdx === null || previewBusy || cropReview) return;
    const index = previewIdx;
    const selectedPath = previewPath;
    const pagePath = pages[index].path;
    previewBusy = true;
    try {
      await invoke('rotate_image', { path: selectedPath, clockwise });
      for (const path of [previewVariants.original, previewVariants.enhanced, selectedPath]) {
        if (path) clearPreviewCache(path);
      }
      const url = await fetchPreview(selectedPath);
      const thumb = await invoke('preview_image', { path: pagePath, maxPx: 320 });
      pages = pages.map((pg, i) => (i === index ? { ...pg, thumb } : pg));
      if (livePage?.path === pagePath) showLivePage(pages[index]);
      if (previewIdx === index && previewPath === selectedPath) previewUrl = url;
    } catch (err) {
      setStatus(String(err), true);
    } finally {
      previewBusy = false;
    }
  }

  function selectCropMode(mode) {
    if (!cropReview || cropBusy) return;
    cropMode = mode;
    if (mode === 'auto') {
      cropDraft = { ...(cropSuggestion || cropReview.crop) };
    } else if (mode === 'full') {
      cropDraft = { x: 0, y: 0, width: cropReview.source_width, height: cropReview.source_height };
    } else if (mode === 'custom') {
      cropDraft = cropSuggestion ? { ...cropSuggestion } : { ...cropDraft };
    }
  }

  function cropSelectionStyle() {
    if (!cropReview || !cropDraft) return '';
    const left = cropDraft.x / cropReview.source_width * 100;
    const top = cropDraft.y / cropReview.source_height * 100;
    const width = cropDraft.width / cropReview.source_width * 100;
    const height = cropDraft.height / cropReview.source_height * 100;
    return `left:${left}%;top:${top}%;width:${width}%;height:${height}%`;
  }

  function startCropDrag(event, handle) {
    if (cropMode !== 'custom' || !cropReview || !cropDraft || cropBusy || !cropStage) return;
    event.preventDefault();
    event.stopPropagation();
    const bounds = cropStage.getBoundingClientRect();
    cropDrag = {
      handle,
      pointerId: event.pointerId,
      startX: event.clientX,
      startY: event.clientY,
      bounds,
      initial: { ...cropDraft },
    };
    cropStage.setPointerCapture(event.pointerId);
  }

  function moveCropDrag(event) {
    if (!cropDrag || event.pointerId !== cropDrag.pointerId) return;
    const { handle, bounds, initial } = cropDrag;
    const dx = (event.clientX - cropDrag.startX) / bounds.width * cropReview.source_width;
    const dy = (event.clientY - cropDrag.startY) / bounds.height * cropReview.source_height;
    const clamp = (value, min, max) => Math.min(max, Math.max(min, value));
    let left = initial.x;
    let top = initial.y;
    let right = initial.x + initial.width;
    let bottom = initial.y + initial.height;
    if (handle === 'move') {
      left = clamp(initial.x + dx, 0, cropReview.source_width - initial.width);
      top = clamp(initial.y + dy, 0, cropReview.source_height - initial.height);
      right = left + initial.width;
      bottom = top + initial.height;
    } else {
      if (handle.includes('w')) left = clamp(initial.x + dx, 0, right - 20);
      if (handle.includes('e')) right = clamp(initial.x + initial.width + dx, left + 20, cropReview.source_width);
      if (handle.includes('n')) top = clamp(initial.y + dy, 0, bottom - 20);
      if (handle.includes('s')) bottom = clamp(initial.y + initial.height + dy, top + 20, cropReview.source_height);
    }
    const expected = cropReview?.suggested_crop
      ? cropReview.suggested_crop.width / cropReview.suggested_crop.height
      : null;
    if (expected && handle !== 'move') {
      const w = right - left;
      const h = bottom - top;
      const anchorsRight = handle.includes('w');
      const anchorsBottom = handle.includes('n');
      if (w / h > expected) {
        const newWidth = Math.round(h * expected);
        if (anchorsRight) left = right - newWidth;
        else right = left + newWidth;
      } else {
        const newHeight = Math.round(w / expected);
        if (anchorsBottom) top = bottom - newHeight;
        else bottom = top + newHeight;
      }
    }
    left = Math.round(left);
    top = Math.round(top);
    right = Math.round(right);
    bottom = Math.round(bottom);
    cropDraft = { x: left, y: top, width: right - left, height: bottom - top };
  }

  function endCropDrag(event) {
    if (!cropDrag || event.pointerId !== cropDrag.pointerId) return;
    if (cropStage?.hasPointerCapture(event.pointerId)) cropStage.releasePointerCapture(event.pointerId);
    cropDrag = null;
  }

  async function resolveCrop(keepCurrent = false) {
    if (previewIdx === null || !cropReview || !cropDraft || previewBusy) return;
    const index = previewIdx;
    const pagePath = pages[index].path;
    const selectedPath = previewPath;
    const changed = !keepCurrent && ['x', 'y', 'width', 'height']
      .some((key) => cropDraft[key] !== cropReview.crop[key]);
    previewBusy = true;
    cropBusy = true;
    try {
      await invoke('apply_crop', { path: pagePath, crop: keepCurrent ? null : { ...cropDraft } });
      pages = pages.map((page, i) => i === index ? { ...page, crop_warning: null } : page);
      if (changed) {
        for (const path of [previewVariants.original, previewVariants.enhanced, selectedPath, pagePath]) {
          if (path) clearPreviewCache(path);
        }
        const url = await fetchPreview(selectedPath);
        const thumb = await invoke('preview_image', { path: pagePath, maxPx: 320 });
        pages = pages.map((page, i) => i === index ? { ...page, thumb } : page);
        if (livePage?.path === pagePath) showLivePage(pages[index]);
        if (previewIdx === index && previewPath === selectedPath) previewUrl = url;
      }
      cropReview = null;
      cropDraft = null;
      cropSuggestion = null;
      cropDrag = null;
      setStatus(changed ? 'Crop applied to all saved versions.' : 'Crop review resolved without changes.', false);
    } catch (err) {
      setStatus(String(err), true);
    } finally {
      cropBusy = false;
      previewBusy = false;
    }
  }

  function openFirstCropReview() {
    const index = pages.findIndex((page) => page.crop_warning);
    if (index >= 0) openPreview(index);
  }

  function navPreview(d) {
    if (previewIdx === null || previewBusy) return;
    const n = previewIdx + d;
    if (n >= 0 && n < pages.length) openPreview(n);
  }

  function onKey(e) {
    if (previewIdx === null) return;
    if (e.key === 'Escape') closePreview();
    else if (e.key === 'ArrowLeft') navPreview(-1);
    else if (e.key === 'ArrowRight') navPreview(1);
  }

  function basename(path) {
    return path.split('/').pop();
  }

  function sideBadge(page) {
    if (/_b\.[^.]+$/i.test(page.path)) return 'back';
    if (selectedRun) return 'photo';
    if (!settings.both_sides) return settings.feed_orientation === 'face-down' ? 'photo' : 'back';
    const back = settings.feed_orientation === 'face-down' ? page.page % 2 === 0 : page.page % 2 === 1;
    return back ? 'back' : 'photo';
  }
</script>

<svelte:window onkeydown={onKey} />

<main class={livePanel ? 'live-panel' : ''}>
  <header>
    <h1>StackFoto</h1>
    <span class="topstats" title="Contents of the output folder">
      {stats.photos.toLocaleString()} photos · {fmtBytes(stats.bytes)}
    </span>
    <button class={showSettings ? 'icon-btn active' : 'icon-btn'} onclick={() => (showSettings = !showSettings)} title="Settings" aria-label="Settings">
      <svg viewBox="0 0 24 24"><line x1="4" y1="21" x2="4" y2="14"/><line x1="4" y1="10" x2="4" y2="3"/><line x1="12" y1="21" x2="12" y2="12"/><line x1="12" y1="8" x2="12" y2="3"/><line x1="20" y1="21" x2="20" y2="16"/><line x1="20" y1="12" x2="20" y2="3"/><line x1="1" y1="14" x2="7" y2="14"/><line x1="9" y1="8" x2="15" y2="8"/><line x1="17" y1="16" x2="23" y2="16"/></svg>
    </button>
  </header>

  {#if showSettings}
    <section class="card reveal">
      <p class="card-label">Appearance</p>
      <div class="formrow">
        <span class="formlabel">Theme</span>
        <div class="seg" aria-label="Appearance theme">
          <button class={theme === 'system' ? 'seg-item on' : 'seg-item'} aria-pressed={theme === 'system'} onclick={() => chooseTheme('system')}>System</button>
          <button class={theme === 'light' ? 'seg-item on' : 'seg-item'} aria-pressed={theme === 'light'} onclick={() => chooseTheme('light')}>Light</button>
          <button class={theme === 'dark' ? 'seg-item on' : 'seg-item'} aria-pressed={theme === 'dark'} onclick={() => chooseTheme('dark')}>Dark</button>
        </div>
      </div>
      <hr class="sep" />
      <p class="card-label">Output</p>
      <div class="formrow">
        <span class="formlabel">Save to</span>
        <input type="text" bind:value={settings.output_dir} />
        <button class="icon-btn" onclick={pickDir} title="Choose folder" aria-label="Choose folder">
          <svg viewBox="0 0 24 24"><path d="M22 19a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h5l2 3h9a2 2 0 0 1 2 2z"/></svg>
        </button>
      </div>
      <hr class="sep" />
      <p class="card-label">Scan</p>
      <div class="formrow">
        <span class="formlabel">Resolution</span>
        <div class="seg">
          <button class={settings.dpi === 300 ? 'seg-item on' : 'seg-item'} onclick={() => (settings.dpi = 300)}>300 dpi</button>
          <button class={settings.dpi === 600 ? 'seg-item on' : 'seg-item'} onclick={() => (settings.dpi = 600)}>600 dpi</button>
        </div>
      </div>
      <div class="formrow">
        <span class="formlabel">Color</span>
        <div class="seg">
          <button class={settings.color_mode === 'color' ? 'seg-item on' : 'seg-item'} onclick={() => (settings.color_mode = 'color')}>Color</button>
          <button class={settings.color_mode === 'gray' ? 'seg-item on' : 'seg-item'} onclick={() => (settings.color_mode = 'gray')}>Grayscale</button>
          <button class={settings.color_mode === 'lineart' ? 'seg-item on' : 'seg-item'} onclick={() => (settings.color_mode = 'lineart')}>B/W</button>
        </div>
      </div>
      <div class="formrow">
        <span class="formlabel">Feed</span>
        <div class="seg">
          <button class={settings.feed_orientation === 'face-up' ? 'seg-item on' : 'seg-item'} onclick={() => (settings.feed_orientation = 'face-up')}>Face up</button>
          <button class={settings.feed_orientation === 'face-down' ? 'seg-item on' : 'seg-item'} onclick={() => (settings.feed_orientation = 'face-down')}>Face down</button>
        </div>
      </div>
      <p class="hint">Face-up simplex captures the physical back; use duplex or face-down simplex for photo sides. Duplex keeps each pair together in both modes.</p>
      <div class="formrow">
        <span class="formlabel">Back sides</span>
        <select aria-label="Back side retention" bind:value={settings.back_mode}>
          <option value="auto">Auto — move blank backs to _backs/</option>
          <option value="always">Always — save every back</option>
          <option value="never">Never — omit encoded backs</option>
        </select>
      </div>
      <div class="formrow">
        <span class="formlabel">Format</span>
        <div class="seg">
          <button class={settings.format === 'jpeg' ? 'seg-item on' : 'seg-item'} onclick={() => (settings.format = 'jpeg')}>JPEG</button>
          <button class={settings.format === 'heic' ? 'seg-item on' : 'seg-item'} onclick={() => (settings.format = 'heic')}>HEIC</button>
          <button class={settings.format === 'png' ? 'seg-item on' : 'seg-item'} onclick={() => (settings.format = 'png')}>PNG</button>
        </div>
      </div>
      <div class="formrow">
        <span class="formlabel">Scan size</span>
        <select class="size-select" aria-label="Scan size preset" bind:value={settings.scan_length_mm}>
          <option value={250}>Safe (250 mm)</option>
          <option value={160}>4×6″ / 10×15 cm (160 mm)</option>
          <option value={190}>5×7″ / 13×18 cm (190 mm)</option>
          <option value={394}>Full length (394 mm)</option>
        </select>
        <input type="number" class="mm-input" min="50" max="394" step="10" aria-label="Custom scan length in mm" bind:value={settings.scan_length_mm} />
      </div>
      <p class="hint">Length along the feed direction; the photo edge fed first determines which dimension this limits. Safe 250 mm avoids clipping unknown sizes. Use a shorter preset only after confirming your feed orientation.</p>
      <p class="hint">Scans are captured raw and encoded to {settings.format === 'jpeg' ? 'JPEG' : settings.format === 'heic' ? 'HEIC' : 'PNG'} in parallel — no feed pauses.</p>
      <hr class="sep" />
      <p class="card-label">Processing &amp; saved copies</p>
      <div class="switches">
        <div class="switch-row">
          <span class="sw-label">Auto-crop photo edges
            <span class="info">
              <svg viewBox="0 0 24 24"><circle cx="12" cy="12" r="10"/><line x1="12" y1="16" x2="12" y2="12"/><line x1="12" y1="8" x2="12.01" y2="8"/></svg>
              <span class="tip">Trims away the scanner background so only the photo remains. Applied to every saved copy (both unenhanced and enhanced). Default: on.</span>
            </span>
          </span>
          <button role="switch" aria-label="Auto-crop photo edges" aria-checked={settings.auto_crop} class={settings.auto_crop ? 'switch on' : 'switch'} onclick={() => (settings.auto_crop = !settings.auto_crop)}><span class="knob"></span></button>
        </div>
        <div class="switch-row">
          <span class="sw-label">De-skew
            <span class="info">
              <svg viewBox="0 0 24 24"><circle cx="12" cy="12" r="10"/><line x1="12" y1="16" x2="12" y2="12"/><line x1="12" y1="8" x2="12.01" y2="8"/></svg>
              <span class="tip">Straightens slightly crooked sheets using the scanner's own hardware before cropping. Applies to all copies. Default: on.</span>
            </span>
          </span>
          <button role="switch" aria-label="De-skew" aria-checked={settings.deskew} class={settings.deskew ? 'switch on' : 'switch'} onclick={() => (settings.deskew = !settings.deskew)}><span class="knob"></span></button>
        </div>
        <div class="switch-row">
          <span class="sw-label">Auto-rotate upright
            <span class="info">
              <svg viewBox="0 0 24 24"><circle cx="12" cy="12" r="10"/><line x1="12" y1="16" x2="12" y2="12"/><line x1="12" y1="8" x2="12.01" y2="8"/></svg>
              <span class="tip">Turns sideways or upside-down photos upright (pixels rotated directly, EXIF Orientation = 1). Applied to every saved copy; photo backs are never rotated. Default: on.</span>
            </span>
          </span>
          <button role="switch" aria-label="Auto-rotate upright" aria-checked={settings.auto_rotate} class={settings.auto_rotate ? 'switch on' : 'switch'} onclick={() => (settings.auto_rotate = !settings.auto_rotate)}><span class="knob"></span></button>
        </div>
        {#if settings.auto_rotate}
          <div class="switch-row">
            <span class="sw-label rot-mode-label">How to rotate</span>
            <select class="rot-select" aria-label="How to rotate" bind:value={settings.auto_rotate_mode}>
              <option value="auto">Auto-detect (faces + brightness)</option>
              <option value="270">Fixed 270° CW (top edge fed first)</option>
              <option value="90">Fixed 90° CW (bottom edge fed first)</option>
              <option value="180">Fixed 180° (fed upside-down)</option>
            </select>
          </div>
        {/if}
        <div class="switch-row">
          <span class="sw-label">Auto-enhance colors
            <span class="info">
              <svg viewBox="0 0 24 24"><circle cx="12" cy="12" r="10"/><line x1="12" y1="16" x2="12" y2="12"/><line x1="12" y1="8" x2="12.01" y2="8"/></svg>
              <span class="tip">Lifts midtones with an anchored tonal curve while preserving black, white, and color hues. When "Save unprocessed-color copy" is also on, only the _a copy is enhanced. Default: on.</span>
            </span>
          </span>
          <button role="switch" aria-label="Auto-enhance colors" aria-checked={settings.auto_enhance} class={settings.auto_enhance ? 'switch on' : 'switch'} onclick={() => (settings.auto_enhance = !settings.auto_enhance)}><span class="knob"></span></button>
        </div>
        <div class="switch-row">
          <span class="sw-label">Advanced color restoration
            <span class="info">
              <svg viewBox="0 0 24 24"><circle cx="12" cy="12" r="10"/><line x1="12" y1="16" x2="12" y2="12"/><line x1="12" y1="8" x2="12.01" y2="8"/></svg>
              <span class="tip">Restores contrast and corrects supported fading casts. Guards preserve monochrome prints and dominant-color scenes. Applied after Auto-enhance; default: off.</span>
            </span>
          </span>
          <button role="switch" aria-label="Advanced color restoration" aria-checked={settings.advanced_color_restoration} class={settings.advanced_color_restoration ? 'switch on' : 'switch'} onclick={() => (settings.advanced_color_restoration = !settings.advanced_color_restoration)}><span class="knob"></span></button>
        </div>
        <div class="switch-row">
          <span class="sw-label">Red-eye correction
            <span class="info">
              <svg viewBox="0 0 24 24"><circle cx="12" cy="12" r="10"/><line x1="12" y1="16" x2="12" y2="12"/><line x1="12" y1="8" x2="12.01" y2="8"/></svg>
              <span class="tip">Corrects only compact red pupils around confidently detected eye landmarks on upright photos. Experimental; default: off.</span>
            </span>
          </span>
          <button role="switch" aria-label="Red-eye correction" aria-checked={settings.red_eye} class={settings.red_eye ? 'switch on' : 'switch'} onclick={() => (settings.red_eye = !settings.red_eye)}><span class="knob"></span></button>
        </div>
        <div class="switch-row">
          <span class="sw-label">Save unprocessed-color copy
            <span class="info">
              <svg viewBox="0 0 24 24"><circle cx="12" cy="12" r="10"/><line x1="12" y1="16" x2="12" y2="12"/><line x1="12" y1="8" x2="12.01" y2="8"/></svg>
              <span class="tip">When color processing changes pixels, saves a pair with identical crop and orientation: name (original colors) and name_a (processed). Only one file is written when all color processing is off or has no effect. Default: on.</span>
            </span>
          </span>
          <button role="switch" aria-label="Save unprocessed-color copy" aria-checked={settings.keep_original} class={settings.keep_original ? 'switch on' : 'switch'} onclick={() => (settings.keep_original = !settings.keep_original)}><span class="knob"></span></button>
        </div>
        <div class="switch-row">
          <span class="sw-label">Retain raw scans
            <span class="info">
              <svg viewBox="0 0 24 24"><circle cx="12" cy="12" r="10"/><line x1="12" y1="16" x2="12" y2="12"/><line x1="12" y1="8" x2="12.01" y2="8"/></svg>
              <span class="tip">Keeps every original PNM, including omitted backs, in a hidden .raw folder inside the batch. These files are large and are excluded from archive statistics. Default: off.</span>
            </span>
          </span>
          <button role="switch" aria-label="Retain raw scans" aria-checked={settings.retain_raw} class={settings.retain_raw ? 'switch on' : 'switch'} onclick={() => (settings.retain_raw = !settings.retain_raw)}><span class="knob"></span></button>
        </div>
      </div>
      <p class="hint out-hint">{outputSummary}</p>
      <hr class="sep" />
      <p class="card-label">Scanner power &amp; recovery (USB)</p>
      <p class="hint power-hint">Read the live sleep and AC power-off timers over USB. Selections change only the draft; Apply writes changed timers once and verifies the returned values. No settings are written when this panel opens. After an interrupted session, switch the scanner off and on, wait for it to appear, then confirm the power cycle below.</p>
      <div class="power-actions">
        <button class="link-btn" onclick={readPower} disabled={powerBusy || scanning || checking}>{powerBusy ? 'Working…' : power ? 'Refresh settings' : 'Read settings'}</button>
        <button class="link-btn" onclick={checkReconnection} disabled={powerBusy || scanning || checking}>Confirm power cycle &amp; reconnect</button>
      </div>
      {#if power}
        <div class="formrow">
          <span class="formlabel">Sleep</span>
          <select aria-label="Sleep delay in minutes" bind:value={powerDraft.sleep_minutes} disabled={!power.sleep_capability || powerBusy}>
            {#each timerValues(power.sleep_capability) as minutes}
              <option value={minutes}>{minutes === 0 ? 'Off' : `${minutes} min`}</option>
            {/each}
          </select>
        </div>
        <div class="formrow">
          <span class="formlabel">AC power off</span>
          <select aria-label="AC power off delay in minutes" bind:value={powerDraft.power_off_minutes} disabled={!power.power_off_capability || powerBusy}>
            {#each timerValues(power.power_off_capability) as minutes}
              <option value={minutes}>{minutes === 0 ? 'Off' : `${minutes} min`}</option>
            {/each}
          </select>
        </div>
        <div class="power-actions">
          <button class="link-btn" onclick={applyPower} disabled={powerBusy || scanning || checking || (powerDraft.sleep_minutes === power.sleep_minutes && powerDraft.power_off_minutes === power.power_off_minutes)}>Apply changes</button>
          <span class="hint">An automatically powered-off scanner needs its power button to switch on again.</span>
        </div>
      {/if}
    </section>
  {/if}

  <section class="meta">
    <button class="meta-head" onclick={() => (showMeta = !showMeta)}>
      <svg class={showMeta ? 'chevron open' : 'chevron'} viewBox="0 0 24 24"><polyline points="9 18 15 12 9 6"/></svg>
      <span class={!settings.year && !settings.topic && !settings.camera ? 'dim' : ''}>{metaSummary}</span>
    </button>
    {#if showMeta}
      <div class="meta-body reveal">
        <div class="row4">
          <label>
            Year taken
            <input type="text" inputmode="numeric" enterkeyhint="next" placeholder="1987" bind:value={settings.year} />
          </label>
          <label>
            Month (1–12, optional)
            <input
              type="number"
              inputmode="numeric"
              enterkeyhint="go"
              min="1"
              max="12"
              step="1"
              placeholder="MM"
              title="Enter a month from 1 to 12, then press Return to scan"
              aria-label="Month, 1 to 12, optional"
              aria-invalid={!monthValid}
              value={settings.month}
              oninput={(event) => (settings.month = event.currentTarget.value)}
              onkeydown={onMonthKey}
              onblur={() => monthValid && normalizeMonth()}
            />
          </label>
          <label class="span2">
            Topic / album
            <input type="text" placeholder="Sizilien mit Oma" bind:value={settings.topic} />
          </label>
        </div>
        <div class="row4">
          <label class="span2">
            Camera (optional)
            <input type="text" placeholder="Canon AE-1" bind:value={settings.camera} />
          </label>
          <div class="switch-row span2 backs">
            <span class="sw-label">Scan backs too ({settings.feed_orientation === 'face-down' ? 'photos face down' : 'photos face up'})
              <span class="info">
                <svg viewBox="0 0 24 24"><circle cx="12" cy="12" r="10"/><line x1="12" y1="16" x2="12" y2="12"/><line x1="12" y1="8" x2="12.01" y2="8"/></svg>
                <span class="tip down">Scans both sides of every photo. Face-up pairs arrive back then photo; face-down pairs arrive photo then back. Face-down also makes simplex scanning capture the photo side.</span>
              </span>
            </span>
            <button role="switch" aria-label="Scan backs too" aria-checked={settings.both_sides} class={settings.both_sides ? 'switch on' : 'switch'} onclick={() => (settings.both_sides = !settings.both_sides)}><span class="knob"></span></button>
          </div>
        </div>
      </div>
    {/if}
  </section>

  {#if scanning}
    <button class="scan stop" onclick={cancel}>
      <svg viewBox="0 0 24 24"><rect x="6" y="6" width="12" height="12" rx="1.5" fill="currentColor" stroke="none"/></svg>
      Stop
    </button>
  {:else}
    <button class="scan" onclick={scan} disabled={scanning || checking}>
      <svg viewBox="0 0 24 24"><path d="M3 7V5a2 2 0 0 1 2-2h2"/><path d="M17 3h2a2 2 0 0 1 2 2v2"/><path d="M21 17v2a2 2 0 0 1-2 2h-2"/><path d="M7 21H5a2 2 0 0 1-2-2v-2"/><line x1="4" y1="12" x2="20" y2="12"/></svg>
      Scan
    </button>
  {/if}

  {#if status}
    <p class="status {statusErr ? 'err' : ''}">
      {#if statusErr}
        <svg viewBox="0 0 24 24"><path d="M10.29 3.86 1.82 18a2 2 0 0 0 1.71 3h16.94a2 2 0 0 0 1.71-3L13.71 3.86a2 2 0 0 0-3.42 0z"/><line x1="12" y1="9" x2="12" y2="13"/><line x1="12" y1="17" x2="12.01" y2="17"/></svg>
      {:else}
        <svg viewBox="0 0 24 24"><circle cx="12" cy="12" r="10"/><line x1="12" y1="16" x2="12" y2="12"/><line x1="12" y1="8" x2="12.01" y2="8"/></svg>
      {/if}
      <span>{status}</span>
      {#if canResume && !scanning}
        <button class="link-btn" onclick={resume}>
          <svg viewBox="0 0 24 24"><polygon points="6 3 20 12 6 21 6 3" fill="currentColor" stroke="none"/></svg>
          Resume batch
        </button>
      {/if}
      {#if !available}
        <button class="link-btn" onclick={recheck} disabled={checking}>
          <svg viewBox="0 0 24 24" class={checking ? 'spin' : ''}><polyline points="23 4 23 10 17 10"/><polyline points="1 20 1 14 7 14"/><path d="M3.51 9a9 9 0 0 1 14.85-3.36L23 10M1 14l4.64 4.36A9 9 0 0 0 20.49 15"/></svg>
          {checking ? 'Checking…' : 'Check again'}
        </button>
      {/if}
    </p>
  {/if}

  <div class="library-bar">
    <div class="seg view-seg" aria-label="Library view">
      <button class={viewMode === 'photos' ? 'seg-item on' : 'seg-item'} onclick={() => (viewMode = 'photos')}>Photos</button>
      <button class={viewMode === 'runs' ? 'seg-item on' : 'seg-item'} onclick={showRuns} disabled={scanning}>Scan runs</button>
    </div>
    {#if selectedRun && viewMode === 'photos'}
      <button class="link-btn run-back" onclick={showRuns}>
        <svg viewBox="0 0 24 24"><polyline points="15 18 9 12 15 6"/></svg>
        All scan runs
      </button>
      <span class="run-title">{selectedRun.name}</span>
    {/if}
    <button
      class={livePanel ? 'icon-btn live-toggle active' : 'icon-btn live-toggle'}
      aria-label="Large preview"
      aria-pressed={livePanel}
      title="Show the current photo in a large side panel"
      onclick={toggleLivePanel}
    >
      <svg viewBox="0 0 24 24"><rect x="3" y="3" width="18" height="18" rx="2"/><line x1="14" y1="3" x2="14" y2="21"/></svg>
      Large preview
    </button>
  </div>

  {#if viewMode === 'photos' && cropWarningCount}
    <div class="crop-alert" role="status">
      <svg viewBox="0 0 24 24"><path d="M10.3 3.7 1.8 18a2 2 0 0 0 1.7 3h17a2 2 0 0 0 1.7-3L13.7 3.7a2 2 0 0 0-3.4 0z"/><line x1="12" y1="9" x2="12" y2="13"/><line x1="12" y1="17" x2="12.01" y2="17"/></svg>
      <span>{cropWarningCount} photo{cropWarningCount > 1 ? 's need' : ' needs'} crop review.</span>
      <button class="link-btn" onclick={openFirstCropReview}>Review crop{cropWarningCount > 1 ? 's' : ''}</button>
    </div>
  {/if}

  <div class="browser-layout">
    <div class="browser-content">
  {#if viewMode === 'runs'}
    {#if runs.length}
      <div class="strip runs">
        {#each runs as run (run.path)}
          <button class="run-card" onclick={() => openRun(run)}>
            <span class="run-cover">
              {#if runCovers[run.path]}
                <img src={runCovers[run.path]} alt="" />
              {:else}
                <svg viewBox="0 0 24 24"><path d="M22 19a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h5l2 3h9a2 2 0 0 1 2 2z"/></svg>
              {/if}
            </span>
            <span class="run-name">{run.name}</span>
            <span class="run-count">{run.photos} photo{run.photos === 1 ? '' : 's'}</span>
          </button>
        {/each}
      </div>
    {:else}
      <div class="empty">
        <svg viewBox="0 0 24 24"><path d="M22 19a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h5l2 3h9a2 2 0 0 1 2 2z"/></svg>
        <p>{runsBusy ? 'Loading scan runs…' : 'No scan runs in this output folder'}</p>
      </div>
    {/if}
  {:else if pages.length}
    <div class="strip">
      {#each pages as p, i (p.path)}
        <button class="thumb" onclick={() => openPreview(i)} title={basename(p.path)}>
          {#if p.thumb}
            <img src={p.thumb} alt="page {p.page}" />
          {:else}
            <span class="nothumb">{p.page}</span>
          {/if}
          <span class="num">{p.page}</span>
          {#if p.crop_warning}<span class="crop-flag" title="Crop review available">!</span>{/if}
          <span class="side {sideBadge(p)}">{sideBadge(p)}</span>
          <span class="label">{basename(p.path)}</span>
        </button>
      {/each}
    </div>
  {:else}
    <div class="empty">
      <svg viewBox="0 0 24 24"><rect x="3" y="3" width="18" height="18" rx="2" ry="2"/><circle cx="8.5" cy="8.5" r="1.5"/><polyline points="21 15 16 10 5 21"/></svg>
      <p>{scanning ? 'Waiting for the first page…' : selectedRun ? 'No pages found in this scan run' : 'Scanned pages appear here live'}</p>
    </div>
  {/if}
    </div>
    {#if livePanel && viewMode === 'photos'}
      <aside class="live-preview" aria-label="Current scan preview">
        <div class="live-preview-head">
          <strong>Current scan</strong>
          {#if livePage}<span>Page {livePage.page}</span>{/if}
        </div>
        {#if livePage && liveUrl}
          <img src={liveUrl} alt="Current scan, page {livePage.page}" />
          <p title={basename(livePage.path)}>{basename(livePage.path)}</p>
        {:else}
          <div class="live-empty">
            <svg viewBox="0 0 24 24"><rect x="3" y="3" width="18" height="18" rx="2"/><circle cx="8.5" cy="8.5" r="1.5"/><polyline points="21 15 16 10 5 21"/></svg>
            <span>Waiting for the first photo…</span>
          </div>
        {/if}
      </aside>
    {/if}
  </div>
</main>

{#if previewIdx !== null}
  <div class="overlay" role="presentation" onclick={closePreview}>
    <div class="preview" role="presentation" onclick={(e) => e.stopPropagation()}>
      {#if cropReview && cropDraft}
        <div
          class="crop-stage"
          role="presentation"
          bind:this={cropStage}
          onpointermove={moveCropDrag}
          onpointerup={endCropDrag}
          onpointercancel={endCropDrag}
        >
          <img src={cropReview.image} alt="Uncropped page {pages[previewIdx].page}" draggable="false" />
          <div
            class={cropMode === 'custom' ? 'crop-selection custom' : 'crop-selection'}
            role="presentation"
            style={cropSelectionStyle()}
            onpointerdown={(event) => startCropDrag(event, 'move')}
          >
            {#if cropMode === 'custom'}
              {#each ['nw', 'n', 'ne', 'e', 'se', 's', 'sw', 'w'] as handle}
                <span class="crop-handle {handle}" role="presentation" onpointerdown={(event) => startCropDrag(event, handle)}></span>
              {/each}
            {/if}
          </div>
        </div>
        <div class="crop-review-panel">
          <div class="crop-review-copy">
            <strong>{cropReview.warning.reason === 'no_crop' ? 'Auto-crop needs review' : 'Review this crop'}</strong>
            {#if cropReview.warning.reason === 'no_crop'}
              <span>No photo edges were detected. Drag the custom frame to crop manually, or keep the full scan.</span>
            {:else}
              {#if cropSuggestion}
                <span>Aspect ratio {cropReview.warning.actual_ratio.toFixed(2)}:1; this batch is usually {cropReview.warning.expected_ratio.toFixed(2)}:1. The suggested crop trims the current frame to match the batch.</span>
              {:else}
                <span>Aspect ratio {cropReview.warning.actual_ratio.toFixed(2)}:1; this batch is usually {cropReview.warning.expected_ratio.toFixed(2)}:1.</span>
              {/if}
            {/if}
          </div>
          <div class="seg crop-options" aria-label="Crop options">
            {#if cropReview.warning.reason !== 'no_crop'}
              <button class={cropMode === 'auto' ? 'seg-item on' : 'seg-item'} disabled={cropBusy} onclick={() => selectCropMode('auto')}>{cropSuggestion ? 'Suggested' : 'Automatic'}</button>
            {/if}
            <button class={cropMode === 'full' ? 'seg-item on' : 'seg-item'} disabled={cropBusy} onclick={() => selectCropMode('full')}>Full scan</button>
            <button class={cropMode === 'custom' ? 'seg-item on' : 'seg-item'} disabled={cropBusy} onclick={() => selectCropMode('custom')}>Custom</button>
          </div>
          <div class="crop-review-actions">
            <span>{cropDraft.width} × {cropDraft.height} px{#if cropMode === 'custom'} · drag the frame or its handles{/if}</span>
            <button class="icon-btn" disabled={cropBusy} onclick={() => resolveCrop(true)}>{cropReview.warning.reason === 'no_crop' ? 'Keep full scan' : 'Keep current'}</button>
            <button class="icon-btn crop-apply" disabled={cropBusy} onclick={() => resolveCrop(false)}>{cropBusy ? 'Applying…' : 'Apply crop'}</button>
          </div>
        </div>
      {:else if previewUrl}
        <img class={previewBusy ? 'rotating' : ''} src={previewUrl} alt="page {pages[previewIdx].page}" />
      {:else}
        <div class="loading">Loading…</div>
      {/if}
      <div class="preview-bar">
        <button class="icon-btn" onclick={() => navPreview(-1)} disabled={previewBusy || previewIdx === 0} title="Previous" aria-label="Previous">
          <svg viewBox="0 0 24 24"><polyline points="15 18 9 12 15 6"/></svg>
        </button>
        <span class="caption">
          {basename(previewPath)}
          · {sideBadge(pages[previewIdx])} side
        </span>
        {#if !cropReview && previewVariants.original && previewVariants.enhanced}
          <div class="seg preview-modes" aria-label="Image version">
            <button class={previewPath === previewVariants.original ? 'seg-item on' : 'seg-item'} disabled={previewBusy} onclick={() => selectVariant('original')}>Original</button>
            <button class={previewPath === previewVariants.enhanced ? 'seg-item on' : 'seg-item'} disabled={previewBusy} onclick={() => selectVariant('enhanced')}>Enhanced</button>
          </div>
        {/if}
        {#if previewBusy}<span class="rotating-label">{cropBusy ? 'Applying crop…' : 'Rotating…'}</span>{/if}
        <button class="icon-btn" onclick={() => rotate(false)} disabled={previewBusy || cropReview} title="Rotate left" aria-label="Rotate left">
          <svg viewBox="0 0 24 24"><polyline points="1 4 1 10 7 10"/><path d="M3.51 15a9 9 0 1 0 2.13-9.36L1 10"/></svg>
        </button>
        <button class="icon-btn" onclick={() => rotate(true)} disabled={previewBusy || cropReview} title="Rotate right" aria-label="Rotate right">
          <svg viewBox="0 0 24 24"><polyline points="23 4 23 10 17 10"/><path d="M20.49 15a9 9 0 1 1-2.13-9.36L23 10"/></svg>
        </button>
        <button class="icon-btn" onclick={() => reveal(previewPath)} title="Reveal in Finder" aria-label="Reveal in Finder">
          <svg viewBox="0 0 24 24"><path d="M22 19a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h5l2 3h9a2 2 0 0 1 2 2z"/></svg>
        </button>
        <button class="icon-btn" onclick={() => navPreview(1)} disabled={previewBusy || previewIdx === pages.length - 1} title="Next" aria-label="Next">
          <svg viewBox="0 0 24 24"><polyline points="9 18 15 12 9 6"/></svg>
        </button>
        <button class="icon-btn" onclick={closePreview} title="Close" aria-label="Close">
          <svg viewBox="0 0 24 24"><line x1="18" y1="6" x2="6" y2="18"/><line x1="6" y1="6" x2="18" y2="18"/></svg>
        </button>
      </div>
    </div>
  </div>
{/if}

<style>
  :global(:root) {
    --bg: #161619;
    --surface: #1e1e22;
    --raised: #27272c;
    --border: rgba(255, 255, 255, 0.07);
    --border-strong: rgba(255, 255, 255, 0.14);
    --text: #f2f2f4;
    --muted: #9c9ca4;
    --faint: #64646c;
    --accent: #0a84ff;
    --accent-hover: #3395ff;
    --danger: #ff453a;
    --seg-active: #3d3d44;
    --hover: rgba(255, 255, 255, 0.03);
  }
  :global(:root[data-theme='light']) {
    --bg: #f5f5f7;
    --surface: #ffffff;
    --raised: #ececf0;
    --border: rgba(0, 0, 0, 0.10);
    --border-strong: rgba(0, 0, 0, 0.18);
    --text: #1d1d1f;
    --muted: #62626a;
    --faint: #86868b;
    --accent: #007aff;
    --accent-hover: #0069d9;
    --danger: #d70015;
    --seg-active: #ffffff;
    --hover: rgba(0, 0, 0, 0.04);
  }
  :global(html, body) {
    margin: 0;
    background: var(--bg);
    color: var(--text);
    font-family: -apple-system, BlinkMacSystemFont, 'SF Pro Text', system-ui, sans-serif;
    -webkit-font-smoothing: antialiased;
    user-select: none;
  }
  svg {
    width: 18px;
    height: 18px;
    fill: none;
    stroke: currentColor;
    stroke-width: 2;
    stroke-linecap: round;
    stroke-linejoin: round;
    flex: none;
  }
  main {
    padding: 16px;
    display: flex;
    flex-direction: column;
    gap: 12px;
    height: 100vh;
    box-sizing: border-box;
    max-width: 860px;
    margin: 0 auto;
    width: 100%;
  }
  main.live-panel {
    max-width: 1280px;
  }

  /* ---- header ---- */
  header {
    display: flex;
    justify-content: space-between;
    align-items: center;
    gap: 12px;
  }
  h1 {
    font-size: 15px;
    margin: 0;
    font-weight: 600;
    letter-spacing: 0.01em;
  }
  .topstats {
    flex: 1;
    text-align: center;
    font-size: 12px;
    color: var(--faint);
    font-variant-numeric: tabular-nums;
  }

  /* ---- cards & sections ---- */
  .card,
  .meta {
    background: var(--surface);
    border: 1px solid var(--border);
    border-radius: 10px;
    padding: 12px;
  }
  .card {
    display: flex;
    flex-direction: column;
    gap: 10px;
    font-size: 13px;
  }
  .card-label {
    margin: 0;
    font-size: 11px;
    font-weight: 600;
    text-transform: uppercase;
    letter-spacing: 0.06em;
    color: var(--faint);
  }
  .reveal {
    animation: reveal 0.18s ease-out;
  }
  @keyframes reveal {
    from { opacity: 0; transform: translateY(-4px); }
  }

  /* ---- collapsible metadata ---- */
  .meta {
    padding: 0;
  }
  .meta-head {
    display: flex;
    align-items: center;
    gap: 6px;
    width: 100%;
    padding: 10px 12px;
    background: none;
    border: none;
    color: var(--text);
    font-size: 13px;
    cursor: pointer;
    text-align: left;
    border-radius: 10px;
  }
  .meta-head:hover {
    background: var(--hover);
  }
  .meta-head .dim {
    color: var(--faint);
  }
  .chevron {
    width: 14px;
    height: 14px;
    color: var(--faint);
    transition: transform 0.15s ease-out;
  }
  .chevron.open {
    transform: rotate(90deg);
  }
  .meta-body {
    display: flex;
    flex-direction: column;
    gap: 10px;
    padding: 0 12px 12px;
    font-size: 13px;
  }

  /* ---- form controls ---- */
  label {
    display: flex;
    flex-direction: column;
    gap: 4px;
    color: var(--muted);
    font-size: 12px;
  }
  .hint {
    color: var(--faint);
    font-size: 11px;
    margin: -4px 0 0 102px;
  }
  .row,
  .row4 {
    display: flex;
    gap: 8px;
  }
  .row4 > label {
    flex: 1;
  }
  .span2 {
    flex: 2 !important;
  }
  /* ---- macOS-style form rows ---- */
  .formrow {
    display: flex;
    align-items: center;
    gap: 10px;
  }
  .formlabel {
    width: 92px;
    flex: none;
    font-size: 13px;
    color: var(--text);
    text-align: right;
  }
  .sep {
    border: none;
    border-top: 1px solid var(--border);
    margin: 2px 0;
  }
  .seg {
    display: flex;
    flex: 1;
    background: var(--raised);
    border: 1px solid var(--border);
    border-radius: 8px;
    padding: 2px;
    gap: 2px;
  }
  .seg-item {
    flex: 1;
    border: none;
    background: none;
    color: var(--muted);
    font-size: 12px;
    padding: 5px 8px;
    border-radius: 6px;
    cursor: pointer;
    transition: background 0.12s, color 0.12s;
  }
  .seg-item:hover {
    color: var(--text);
  }
  .seg-item.on {
    background: var(--seg-active);
    color: var(--text);
    box-shadow: 0 1px 3px rgba(0, 0, 0, 0.2);
  }
  .switches {
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: 4px 24px;
  }
  .switch-row {
    display: flex;
    justify-content: space-between;
    align-items: center;
    gap: 10px;
    padding: 3px 0;
  }
  .switch-row.backs {
    align-self: end;
    padding-bottom: 2px;
  }
  .switch-row > span {
    font-size: 13px;
    color: var(--text);
  }
  .sw-label {
    display: inline-flex;
    align-items: center;
    gap: 5px;
  }
  .out-hint {
    margin: 8px 0 2px;
    line-height: 1.45;
  }
  .power-hint {
    margin: 0;
    line-height: 1.45;
  }
  .power-actions {
    display: flex;
    align-items: center;
    gap: 16px;
  }
  .power-actions .hint {
    margin: 0;
    line-height: 1.4;
  }
  .rot-mode-label {
    color: var(--muted) !important;
    font-size: 12px !important;
    padding-left: 8px;
  }
  input.mm-input {
    flex: none;
    width: 86px;
    text-align: right;
  }
  select.rot-select {
    flex: none;
    width: auto;
    max-width: 220px;
    font-size: 12px;
    padding: 4px 6px;
  }
  .info {
    position: relative;
    display: inline-flex;
    color: var(--faint);
    cursor: help;
  }
  .info:hover {
    color: var(--muted);
  }
  .info > svg {
    width: 13px;
    height: 13px;
  }
  .info .tip {
    position: absolute;
    bottom: calc(100% + 8px);
    left: -10px;
    width: 230px;
    background: var(--raised);
    border: 1px solid var(--border-strong);
    border-radius: 8px;
    padding: 8px 10px;
    font-size: 11.5px;
    font-weight: 400;
    line-height: 1.45;
    color: var(--text);
    box-shadow: 0 8px 24px rgba(0, 0, 0, 0.5);
    opacity: 0;
    pointer-events: none;
    transform: translateY(3px);
    transition: opacity 0.12s, transform 0.12s;
    z-index: 20;
  }
  .info .tip.down {
    bottom: auto;
    top: calc(100% + 8px);
    transform: translateY(-3px);
  }
  .info:hover .tip,
  .info:focus .tip {
    opacity: 1;
    transform: none;
  }
  .switch {
    position: relative;
    width: 38px;
    height: 22px;
    flex: none;
    border-radius: 11px;
    background: var(--raised);
    border: 1px solid var(--border);
    cursor: pointer;
    padding: 0;
    transition: background 0.15s, border-color 0.15s;
  }
  .switch .knob {
    position: absolute;
    top: 2px;
    left: 2px;
    width: 16px;
    height: 16px;
    border-radius: 50%;
    background: #8e8e96;
    transition: left 0.15s, background 0.15s;
  }
  .switch.on {
    background: var(--accent);
    border-color: transparent;
  }
  .switch.on .knob {
    left: 18px;
    background: #fff;
  }
  input,
  select {
    background: var(--raised);
    border: 1px solid var(--border);
    border-radius: 6px;
    color: var(--text);
    padding: 6px 8px;
    font-size: 13px;
    flex: 1;
    width: 100%;
    box-sizing: border-box;
    transition: border-color 0.12s, box-shadow 0.12s;
  }
  input::placeholder {
    color: var(--faint);
  }
  input:focus,
  select:focus {
    outline: none;
    border-color: var(--accent);
    box-shadow: 0 0 0 3px rgba(10, 132, 255, 0.25);
  }
  input[aria-invalid='true'] {
    border-color: var(--danger);
  }
  input[aria-invalid='true']:focus {
    box-shadow: 0 0 0 3px rgba(255, 69, 58, 0.2);
  }

  /* ---- buttons ---- */
  .icon-btn {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    gap: 6px;
    background: none;
    border: 1px solid var(--border);
    border-radius: 6px;
    color: var(--muted);
    cursor: pointer;
    padding: 6px;
    transition: color 0.12s, border-color 0.12s, transform 0.06s;
  }
  .icon-btn:hover,
  .icon-btn.active {
    color: var(--text);
    border-color: var(--border-strong);
  }
  .icon-btn:active {
    transform: scale(0.94);
  }
  .icon-btn:disabled {
    opacity: 0.4;
    cursor: default;
    transform: none;
  }
  .icon-btn svg {
    width: 16px;
    height: 16px;
  }
  .link-btn {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    background: none;
    border: none;
    color: var(--accent);
    cursor: pointer;
    font-size: 12px;
    padding: 2px 4px;
  }
  .link-btn:hover {
    color: var(--accent-hover);
  }
  .link-btn:disabled {
    opacity: 0.5;
    cursor: default;
  }
  .link-btn svg {
    width: 12px;
    height: 12px;
  }
  .spin {
    animation: spin 1s linear infinite;
  }
  @keyframes spin {
    to { transform: rotate(360deg); }
  }

  /* ---- hero scan button ---- */
  .scan {
    display: flex;
    align-items: center;
    justify-content: center;
    gap: 10px;
    font-size: 19px;
    font-weight: 600;
    padding: 20px;
    border: none;
    border-radius: 12px;
    background: var(--accent);
    color: white;
    cursor: pointer;
    box-shadow: 0 4px 16px rgba(10, 132, 255, 0.25);
    transition: background 0.12s, transform 0.06s, box-shadow 0.12s;
  }
  .scan:hover:not(:disabled) {
    background: var(--accent-hover);
  }
  .scan:active:not(:disabled) {
    transform: scale(0.985);
  }
  .scan svg {
    width: 22px;
    height: 22px;
  }
  .scan.stop {
    background: var(--danger);
    box-shadow: 0 4px 16px rgba(255, 69, 58, 0.25);
    animation: pulse 1.6s ease-out infinite;
  }
  @keyframes pulse {
    0% { box-shadow: 0 0 0 0 rgba(255, 69, 58, 0.45); }
    70% { box-shadow: 0 0 0 12px rgba(255, 69, 58, 0); }
    100% { box-shadow: 0 0 0 0 rgba(255, 69, 58, 0); }
  }
  .scan:disabled {
    background: var(--raised);
    color: var(--faint);
    cursor: default;
    box-shadow: none;
  }

  /* ---- status line ---- */
  .status {
    display: flex;
    align-items: center;
    gap: 8px;
    margin: 0;
    font-size: 12px;
    color: var(--muted);
    min-height: 1em;
  }
  .status svg {
    width: 14px;
    height: 14px;
    color: var(--faint);
  }
  .status.err {
    color: var(--danger);
  }
  .status.err svg {
    color: var(--danger);
  }
  .status > span {
    white-space: pre-line;
  }

  /* ---- photo and scan-run browser ---- */
  .library-bar {
    display: flex;
    align-items: center;
    gap: 10px;
    min-height: 30px;
  }
  .view-seg {
    flex: 0 0 230px;
  }
  .seg-item:disabled {
    opacity: 0.45;
    cursor: default;
  }
  .run-back {
    flex: none;
  }
  .run-back svg {
    width: 14px;
    height: 14px;
  }
  .run-title {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    color: var(--muted);
    font-size: 12px;
  }
  .live-toggle {
    margin-left: auto;
    flex: none;
    padding: 5px 8px;
    font-size: 12px;
  }
  .browser-layout {
    flex: 1;
    min-height: 0;
    display: flex;
    gap: 12px;
  }
  .browser-content {
    flex: 1;
    min-width: 0;
    min-height: 0;
    display: flex;
    flex-direction: column;
  }
  .live-preview {
    flex: 0 0 clamp(300px, 38vw, 480px);
    min-width: 0;
    min-height: 0;
    display: flex;
    flex-direction: column;
    gap: 10px;
    padding: 12px;
    border: 1px solid var(--border);
    border-radius: 10px;
    background: var(--surface);
  }
  .live-preview-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    font-size: 12px;
  }
  .live-preview-head span {
    color: var(--faint);
    font-variant-numeric: tabular-nums;
  }
  .live-preview > img {
    flex: 1;
    width: 100%;
    min-height: 0;
    object-fit: contain;
  }
  .live-preview > p {
    margin: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    color: var(--faint);
    font-size: 11px;
  }
  .live-empty {
    flex: 1;
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: 10px;
    color: var(--faint);
    font-size: 12px;
  }
  .live-empty svg {
    width: 28px;
    height: 28px;
    stroke-width: 1.5;
  }
  .runs {
    grid-template-columns: repeat(auto-fill, minmax(150px, 1fr));
  }
  .run-card {
    display: flex;
    flex-direction: column;
    align-items: stretch;
    gap: 5px;
    padding: 6px;
    border: 1px solid var(--border);
    border-radius: 9px;
    background: var(--surface);
    color: var(--text);
    cursor: pointer;
    text-align: left;
    transition: border-color 0.12s, transform 0.12s;
  }
  .run-card:hover {
    border-color: var(--border-strong);
    transform: translateY(-2px);
  }
  .run-cover {
    display: flex;
    align-items: center;
    justify-content: center;
    height: 120px;
    overflow: hidden;
    border-radius: 5px;
    background: var(--raised);
    color: var(--faint);
  }
  .run-cover img {
    width: 100%;
    height: 100%;
    object-fit: cover;
  }
  .run-cover svg {
    width: 30px;
    height: 30px;
  }
  .run-name {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-size: 12px;
    padding: 0 2px;
  }
  .run-count {
    color: var(--faint);
    font-size: 11px;
    padding: 0 2px 2px;
  }

  .crop-alert {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 8px 12px;
    border: 1px solid rgba(255, 159, 10, 0.35);
    border-radius: 8px;
    background: rgba(255, 159, 10, 0.08);
    color: var(--text);
    font-size: 12px;
  }
  .crop-alert > svg {
    color: #ff9f0a;
    width: 17px;
  }
  .crop-alert > span {
    flex: 1;
  }

  /* ---- thumbnail grid ---- */
  .strip {
    flex: 1;
    overflow-y: auto;
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(104px, 1fr));
    gap: 10px;
    align-content: start;
    padding: 2px;
  }
  .thumb {
    position: relative;
    border: 1px solid var(--border);
    border-radius: 8px;
    background: var(--surface);
    color: var(--text);
    padding: 4px;
    cursor: pointer;
    min-height: 60px;
    animation: pop 0.25s ease-out;
    transition: transform 0.12s, box-shadow 0.12s, border-color 0.12s;
  }
  @keyframes pop {
    from { opacity: 0; transform: scale(0.85); }
  }
  .thumb:hover {
    transform: translateY(-2px);
    border-color: var(--border-strong);
    box-shadow: 0 8px 20px rgba(0, 0, 0, 0.4);
  }
  .thumb img {
    width: 100%;
    height: 110px;
    object-fit: cover;
    display: block;
    border-radius: 5px;
  }
  .thumb .num {
    position: absolute;
    top: 8px;
    left: 8px;
    background: rgba(0, 0, 0, 0.65);
    color: #fff;
    border-radius: 4px;
    font-size: 11px;
    padding: 1px 5px;
    font-variant-numeric: tabular-nums;
  }
  .thumb .crop-flag {
    position: absolute;
    top: 30px;
    left: 8px;
    width: 18px;
    height: 18px;
    display: grid;
    place-items: center;
    border-radius: 50%;
    background: #ff9f0a;
    color: #171717;
    font-size: 12px;
    font-weight: 700;
    box-shadow: 0 1px 5px rgba(0, 0, 0, 0.35);
  }
  .thumb .side {
    position: absolute;
    top: 8px;
    right: 8px;
    border-radius: 4px;
    font-size: 10px;
    padding: 1px 5px;
    text-transform: uppercase;
    letter-spacing: 0.04em;
  }
  .thumb .side.photo {
    background: rgba(10, 132, 255, 0.85);
    color: #fff;
  }
  .thumb .side.back {
    background: rgba(0, 0, 0, 0.6);
    color: #c7c7cc;
  }
  .thumb .label {
    position: absolute;
    left: 4px;
    right: 4px;
    bottom: 4px;
    padding: 10px 6px 4px;
    font-size: 10px;
    color: var(--text);
    background: linear-gradient(transparent, rgba(0, 0, 0, 0.8));
    border-radius: 0 0 5px 5px;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
    opacity: 0;
    transition: opacity 0.12s;
  }
  .thumb:hover .label {
    opacity: 1;
  }
  .nothumb {
    display: block;
    padding: 20px;
    color: var(--faint);
  }

  /* ---- empty state ---- */
  .empty {
    flex: 1;
    border: 1px dashed var(--border);
    border-radius: 10px;
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: 10px;
    color: var(--faint);
  }
  .empty svg {
    width: 28px;
    height: 28px;
    stroke-width: 1.5;
  }
  .empty p {
    margin: 0;
    font-size: 13px;
  }

  /* ---- preview overlay ---- */
  .overlay {
    position: fixed;
    inset: 0;
    background: rgba(0, 0, 0, 0.6);
    backdrop-filter: blur(10px);
    -webkit-backdrop-filter: blur(10px);
    display: flex;
    align-items: center;
    justify-content: center;
    z-index: 10;
    animation: fadein 0.15s ease-out;
  }
  @keyframes fadein {
    from { opacity: 0; }
  }
  .preview {
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: 12px;
    max-width: 90vw;
  }
  .preview img {
    max-width: 88vw;
    max-height: 76vh;
    border-radius: 8px;
    box-shadow: 0 12px 48px rgba(0, 0, 0, 0.6);
    transition: opacity 0.15s;
  }
  .preview img.rotating {
    opacity: 0.4;
  }
  .preview .loading {
    color: var(--muted);
    padding: 40px;
  }
  .crop-stage {
    position: relative;
    line-height: 0;
    touch-action: none;
    user-select: none;
  }
  .preview .crop-stage img {
    max-width: 88vw;
    max-height: 56vh;
    border-radius: 8px;
    pointer-events: none;
  }
  .crop-selection {
    position: absolute;
    box-sizing: border-box;
    border: 2px solid #ff9f0a;
    box-shadow: 0 0 0 9999px rgba(0, 0, 0, 0.55);
  }
  .crop-selection.custom {
    cursor: move;
  }
  .crop-handle {
    position: absolute;
    width: 12px;
    height: 12px;
    box-sizing: border-box;
    border: 2px solid #ff9f0a;
    border-radius: 50%;
    background: var(--surface);
    transform: translate(-50%, -50%);
  }
  .crop-handle.nw, .crop-handle.n, .crop-handle.ne { top: 0; }
  .crop-handle.sw, .crop-handle.s, .crop-handle.se { top: 100%; }
  .crop-handle.w, .crop-handle.e { top: 50%; }
  .crop-handle.nw, .crop-handle.w, .crop-handle.sw { left: 0; }
  .crop-handle.ne, .crop-handle.e, .crop-handle.se { left: 100%; }
  .crop-handle.n, .crop-handle.s { left: 50%; }
  .crop-handle.nw, .crop-handle.se { cursor: nwse-resize; }
  .crop-handle.ne, .crop-handle.sw { cursor: nesw-resize; }
  .crop-handle.n, .crop-handle.s { cursor: ns-resize; }
  .crop-handle.w, .crop-handle.e { cursor: ew-resize; }
  .crop-review-panel {
    display: flex;
    flex-direction: column;
    gap: 8px;
    width: min(88vw, 620px);
    box-sizing: border-box;
    padding: 10px 12px;
    border: 1px solid rgba(255, 159, 10, 0.35);
    border-radius: 10px;
    background: var(--surface);
  }
  .crop-review-copy {
    display: flex;
    align-items: baseline;
    gap: 8px;
    font-size: 12px;
  }
  .crop-review-copy strong {
    flex: none;
    color: #ff9f0a;
  }
  .crop-review-copy span {
    color: var(--muted);
  }
  .crop-options {
    flex: none;
  }
  .crop-review-actions {
    display: flex;
    align-items: center;
    justify-content: flex-end;
    flex-wrap: wrap;
    gap: 8px;
  }
  .crop-review-actions > span {
    flex: 1;
    color: var(--muted);
    font-size: 11px;
    font-variant-numeric: tabular-nums;
  }
  .crop-review-actions .icon-btn {
    padding: 5px 9px;
    font-size: 12px;
  }
  .crop-review-actions .crop-apply {
    background: var(--accent);
    border-color: var(--accent);
    color: #fff;
  }
  .preview-bar {
    display: flex;
    flex-wrap: wrap;
    justify-content: center;
    align-items: center;
    gap: 6px;
    max-width: 92vw;
    background: var(--surface);
    border: 1px solid var(--border);
    border-radius: 10px;
    padding: 6px 10px;
  }
  .preview-modes {
    flex: 0 0 170px;
  }
  .preview-modes .seg-item {
    padding: 4px 6px;
    font-size: 11px;
  }
  .rotating-label {
    color: var(--muted);
    font-size: 12px;
    white-space: nowrap;
  }
  .caption {
    font-size: 12px;
    color: var(--muted);
    max-width: 24vw;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    padding: 0 4px;
  }
</style>
