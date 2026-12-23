// ui/boot.js — shared UI primitives + re-dispatch after page modules load.
//
// app.js renders the initial page while it is still executing, before the
// pages/*.js scripts below it have replaced PAGES.<id>. One re-dispatch fixes
// the boot screen; every later navigation picks the module up on its own.
// `PAGES` and `CURRENT_PAGE` are classic-script top-level bindings, so they are
// shared with this file without any export.
//
// Primitives live here, not in a new ui/primitives.js, because dashboard.rs
// embeds an explicit asset list: a new file would 404 in the real binary
// (the preview harness serves from disk and would mask it, the same trap as
// pages/home.js). If ui/primitives.js is added to the embed list, this block
// can move there unchanged. Patterns follow the WAI-ARIA APG dialog pattern
// and unify the drawer/modal shells combos.js, keys.js and providers.js each
// hand-rolled: role=dialog, aria-modal, labelledby, focus moved in on open,
// Tab trapped while open, Escape closes, focus returned on close.
(function () {
  // One shared stylesheet tag per lane: a page module ships its own rules
  // without a second Rust include and without touching app.css.
  window.uiStyle = function (id, css) {
    let el = document.getElementById('ui-style-' + id);
    if (!el) {
      el = document.createElement('style');
      el.id = 'ui-style-' + id;
      document.head.appendChild(el);
    }
    el.textContent = css;
  };

  // ── shared primitives: drawer / modal / toast / announce / states ──────
  const FOCUSABLE = 'a[href], button:not([disabled]), input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])';
  let dialogSeq = 0;
  const dialogStack = []; // [{ scrim, prevFocus, prevOverflow, onClose, abort, overlay }]

  // One overlay stack for every modal surface (boot dialogs, keys modal,
  // shell palette/drawer, kit Drawer/Popover). Registration order is paint
  // order: each entry gets the next z-index, and only the top entry may
  // answer Escape/Tab. Before this, z-indexes were hand-picked per file
  // (keys 70, palette 90, boot 60+depth*10), so a confirm opened from the
  // keys modal painted *behind* it and Escape closed the form underneath.
  const overlayStack = [];
  // Monotonic z: deriving it from stack length reuses a live entry's
  // z-index after a mid-stack release, so the newest overlay can paint
  // under an older one while owning Escape. Reset only when empty.
  let overlayZ = 80;
  window.uiOverlay = {
    push(el, kind) {
      const entry = { el: el || null, kind: kind || 'modal' };
      overlayStack.push(entry);
      if (el && el.style) el.style.zIndex = String(overlayZ);
      overlayZ += 10;
      return {
        entry,
        isTop: () => overlayStack[overlayStack.length - 1] === entry,
        release: () => {
          const i = overlayStack.indexOf(entry);
          if (i >= 0) overlayStack.splice(i, 1);
          if (!overlayStack.length) overlayZ = 80;
        },
      };
    },
    top: () => overlayStack[overlayStack.length - 1] || null,
    depth: () => overlayStack.length,
    // True when a modal/palette/popover is up (the narrow nav drawer does
    // not block the palette guard by itself; shell checks depth directly).
    hasModal: () => overlayStack.some((e) => e.kind !== 'drawer-nav'),
  };

  function focusables(root) {
    return [...root.querySelectorAll(FOCUSABLE)]
      .filter((el) => !el.hidden && el.offsetParent !== null);
  }

  function closeDialog() {
    const st = dialogStack.pop();
    if (!st) return;
    st.abort.abort();
    if (st.overlay) st.overlay.release();
    st.scrim.remove();
    if (!dialogStack.length) document.documentElement.style.overflow = st.prevOverflow || '';
    if (st.onClose) { try { st.onClose(); } catch (e) { console.error('dialog onClose failed', e); } }
    // A select list opened inside the dialog lives on <body>; never orphan it.
    if (window.uiCloseSelects) window.uiCloseSelects();
    if (st.prevFocus && st.prevFocus.focus && st.prevFocus.isConnected
        && st.prevFocus.offsetParent !== null) {
      try { st.prevFocus.focus(); } catch (e) { /* gone */ }
    }
  }

  // openDialog({ kind: 'drawer'|'modal', title, body, foot, mount, onClose,
  //              initialFocus, dismissible }) -> dialog element.
  // Dialogs stack (a confirm modal can sit over a drawer); Escape and the
  // Tab trap act on the topmost dialog only, and closing it returns focus
  // to the control that opened it, inside the dialog underneath.
  function openDialog(opts) {
    const o = opts || {};
    const kind = o.kind === 'modal' ? 'modal' : 'drawer';
    const titleId = 'ui-dialog-title-' + (++dialogSeq);
    const scrim = document.createElement('div');
    scrim.className = 'ui-scrim' + (kind === 'modal' ? ' center' : '');
    scrim.innerHTML =
      '<div class="' + (kind === 'modal' ? 'ui-modal' : 'ui-drawer') + '" role="dialog" aria-modal="true" aria-labelledby="' + titleId + '" tabindex="-1">' +
        '<div class="ui-drawer-head"><h2 id="' + titleId + '"></h2>' +
          '<button type="button" class="ui-iconbtn" data-ui-close aria-label="Close" style="margin-left:auto">' +
            '<span class="material-symbols-outlined" aria-hidden="true">close</span></button>' +
        '</div>' +
        '<div class="ui-drawer-body">' + (o.body || '') + '</div>' +
        (o.foot ? '<div class="ui-drawer-foot">' + o.foot + '</div>' : '') +
      '</div>';
    // Title via textContent: callers pass plain text, never markup.
    scrim.querySelector('h2').textContent = o.title || '';
    document.body.appendChild(scrim);
    const dialog = scrim.firstElementChild;
    const abort = new AbortController();
    const ac = abort.signal;
    const state = {
      scrim,
      prevFocus: document.activeElement,
      prevOverflow: document.documentElement.style.overflow,
      onClose: o.onClose,
      abort,
    };
    state.overlay = window.uiOverlay.push(scrim, kind);
    dialogStack.push(state);
    document.documentElement.style.overflow = 'hidden';
    scrim.querySelector('[data-ui-close]').addEventListener('click', closeDialog, { signal: ac });
    if (o.dismissible !== false) {
      scrim.addEventListener('mousedown', (e) => { if (e.target === scrim) closeDialog(); }, { signal: ac });
    }
    document.addEventListener('keydown', (e) => {
      if (!state.overlay.isTop()) return;
      if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); closeDialog(); return; }
      if (e.key !== 'Tab') return;
      const items = focusables(dialog);
      if (!items.length) { e.preventDefault(); dialog.focus(); return; }
      const first = items[0];
      const last = items[items.length - 1];
      if (e.shiftKey && (document.activeElement === first || !dialog.contains(document.activeElement))) {
        e.preventDefault(); last.focus();
      } else if (!e.shiftKey && (document.activeElement === last || !dialog.contains(document.activeElement))) {
        e.preventDefault(); first.focus();
      }
    }, { signal: ac, capture: true });
    if (o.mount) { try { o.mount(dialog); } catch (e) { console.error('dialog mount failed', e); } }
    const initial = (o.initialFocus && dialog.querySelector(o.initialFocus)) || focusables(dialog)[0] || dialog;
    try { initial.focus(); } catch (e) { /* noop */ }
    return dialog;
  }

  // aria-live announcements: polite for status, assertive for errors. The
  // regions are created once and kept; text is set in a later frame so
  // screen readers pick up repeat messages.
  function liveRegion(kind) {
    const id = 'ui-live-' + kind;
    let el = document.getElementById(id);
    if (!el) {
      el = document.createElement('div');
      el.id = id;
      el.className = 'sr-only';
      el.setAttribute('role', kind === 'assertive' ? 'alert' : 'status');
      el.setAttribute('aria-live', kind);
      document.body.appendChild(el);
    }
    return el;
  }
  function announce(msg, assertive) {
    const el = liveRegion(assertive ? 'assertive' : 'polite');
    el.textContent = '';
    requestAnimationFrame(() => { el.textContent = String(msg == null ? '' : msg); });
  }

  // One toast owner: app.js toast() owns #toast, its timer, and the live
  // regions. This used to be a second implementation with its own timer
  // (2.4s even for errors), so either dialect could hide the other's
  // message early. Delegate; the fallback only runs if app.js failed.
  function uiToast(msg, ok = true) {
    if (typeof window.toast === 'function') { window.toast(msg, ok); return; }
    const raw = typeof msg === 'string' ? msg : ((msg && msg.detail) || (msg && msg.ok ? 'saved \u2713' : 'error'));
    const text = ok ? raw
      : ((typeof plainErrorText === 'function' ? plainErrorText(raw) : raw) || 'Something went wrong.');
    const t = document.getElementById('toast');
    if (t) {
      t.removeAttribute('role');
      t.textContent = text;
      t.style.background = ok ? 'var(--ok)' : 'var(--bad)';
      t.style.opacity = 1;
      clearTimeout(t.__hide);
      t.__hide = setTimeout(() => { t.style.opacity = 0; }, ok ? 2400 : 8000);
    }
    announce(text, !ok);
  }

  // Mandatory list states (UI-PLAN): loading / empty / error with retry.
  const escHtml = (s) => (typeof esc === 'function' ? esc(s) : String(s == null ? '' : s));
  const stateLoading = (label) =>
    '<div class="ui-empty" role="status"><div class="ui-skel" style="width:min(320px,80%)" aria-hidden="true"></div>' +
    '<span>' + escHtml(label || 'Loading…') + '</span></div>';
  const stateEmpty = (icon, text, actionHtml) =>
    '<div class="ui-empty"><span class="material-symbols-outlined" aria-hidden="true">' + escHtml(icon || 'inbox') + '</span>' +
    '<span>' + escHtml(text || 'Nothing here yet.') + '</span>' + (actionHtml || '') + '</div>';
  const stateError = (text, retryAttrs) =>
    '<div class="ui-error" role="alert">' + escHtml(
      (typeof plainErrorText === 'function' ? plainErrorText(text) : text) || 'Something went wrong.') +
    ' <button type="button" class="ui-btn ghost" ' + (retryAttrs || '') + '>Retry</button></div>';

  // ── design-system render helpers (window.ui) ───────────────────────────
  // One dialect: pages render shared components through these instead of
  // hand-rolling markup in per-page uiStyle() blocks. Every helper returns
  // an HTML string with caller text escaped; only the documented options
  // become attributes, so page code cannot inject arbitrary attrs through
  // them. CSS lives in ui/ui.css (inventory in its header comment).
  //   ui.btn(label, {kind, icon, id, cls, disabled, ariaLabel, title, attrs})
  //   ui.badge(text, tone)            tone: ok|warn|err|accent|''
  //   ui.kpi({label, value, sub, delta, deltaTone, icon, tone, spark, title})
  //   ui.compactStat({label, value, icon})
  //   ui.shareBar({label, value, pct, tone, inline})
  //   ui.card({title, sub, actions, body, foot, cls, labelledBy})
  //   ui.pageHead({title, sub, actions, crumbs})
  //   ui.toolbar(innerHtml, {standalone, wrap, label})
  //   ui.segmented([{value,label,pressed,disabled}], {label})
  //   ui.search({id, label, placeholder, value})
  //   ui.field({id, label, help, error, control})  control = input html
  //   ui.switchField({id, label, checked, disabled, help})
  //   ui.tableWrap(tableHtml, {label, dense, flush, stickyFirst})
  //   ui.fmtCompact(n) / ui.fmtExact(n) / ui.fmtPct(x, digits)
  const attr = (name, v) => (v == null || v === '' ? '' : ' ' + name + '="' + escHtml(v) + '"');
  const iconHtml = (name) =>
    name ? '<span class="material-symbols-outlined" aria-hidden="true">' + escHtml(name) + '</span>' : '';

  function uiBtn(label, opts) {
    const o = opts || {};
    const kind = ['primary', 'ghost', 'danger'].includes(o.kind) ? ' ' + o.kind : '';
    const cls = 'ui-btn' + kind + (o.sm ? ' sm' : '') + (o.cls ? ' ' + escHtml(o.cls) : '');
    return '<button type="button" class="' + cls + '"' +
      attr('id', o.id) + attr('aria-label', o.ariaLabel) + attr('title', o.title) +
      (o.disabled ? ' disabled' : '') + (o.attrs || '') + '>' +
      iconHtml(o.icon) + escHtml(label) + '</button>';
  }

  function uiBadge(text, tone, opts) {
    const o = opts || {};
    const t = ['ok', 'warn', 'err', 'accent'].includes(tone) ? ' ' + tone : '';
    return '<span class="ui-badge' + t + '"' + attr('title', o.title) + '>' +
      (o.dot ? '<span class="ui-dot" aria-hidden="true"></span>' : '') + escHtml(text) + '</span>';
  }

  function uiKpi(opts) {
    const o = opts || {};
    const tone = ['err', 'warn'].includes(o.tone) ? ' ' + o.tone : '';
    const deltaTone = ['up', 'down', 'flat'].includes(o.deltaTone) ? o.deltaTone : 'flat';
    return '<div class="ui-kpi">' +
      '<div class="ui-kpi-label">' + iconHtml(o.icon) + escHtml(o.label || '') + '</div>' +
      '<div class="ui-kpi-value' + tone + '"' + attr('title', o.title) + '>' + escHtml(o.value == null ? '—' : o.value) + '</div>' +
      (o.sub ? '<div class="ui-kpi-sub">' + escHtml(o.sub) + '</div>' : '') +
      (o.delta ? '<div class="ui-kpi-delta ' + deltaTone + '">' + escHtml(o.delta) + '</div>' : '') +
      (o.spark ? '<div class="ui-kpi-spark" aria-hidden="true">' + o.spark + '</div>' : '') +
      '</div>';
  }

  function uiCompactStat(opts) {
    const o = opts || {};
    return '<div class="ui-stat-item">' + iconHtml(o.icon) +
      '<span class="ui-stat-label">' + escHtml(o.label || '') + '</span>' +
      '<span class="ui-stat-value"' + attr('title', o.title) + '>' + escHtml(o.value == null ? '—' : o.value) + '</span></div>';
  }

  function uiShareBar(opts) {
    const o = opts || {};
    const pct = Math.max(0, Math.min(100, Number(o.pct) || 0));
    const tone = ['warn', 'err', 'muted'].includes(o.tone) ? ' ' + o.tone : '';
    const head = o.inline ? '' :
      '<div class="ui-share-head"><span class="ui-share-label">' + escHtml(o.label || '') + '</span>' +
      (o.value != null ? '<span class="ui-share-value">' + escHtml(o.value) + '</span>' : '') + '</div>';
    return '<div class="ui-share' + (o.inline ? ' inline' : '') + '">' + head +
      '<div class="ui-share-track" role="img" aria-label="' +
      escHtml((o.label || 'share') + ' ' + pct.toFixed(1) + '%') + '">' +
      '<div class="ui-share-fill' + tone + '" style="width:' + pct.toFixed(1) + '%"></div></div></div>';
  }

  function uiCard(opts) {
    const o = opts || {};
    const head = (o.title || o.actions)
      ? '<div class="ui-card-head"><div><h2' + attr('id', o.labelledBy) + '>' + escHtml(o.title || '') + '</h2>' +
        (o.sub ? '<div class="ui-card-sub">' + escHtml(o.sub) + '</div>' : '') + '</div>' +
        (o.actions ? '<div class="ui-actions">' + o.actions + '</div>' : '') + '</div>'
      : '';
    return '<section class="ui-card' + (o.cls ? ' ' + escHtml(o.cls) : '') + '"' +
      (o.labelledBy ? ' aria-labelledby="' + escHtml(o.labelledBy) + '"' : '') + '>' + head +
      '<div class="ui-card-body' + (o.flush ? ' flush' : '') + '">' + (o.body || '') + '</div>' +
      (o.foot ? '<div class="ui-card-foot">' + o.foot + '</div>' : '') + '</section>';
  }

  function uiPageHead(opts) {
    const o = opts || {};
    return '<div class="ui-phead"><div class="ui-phead-main">' +
      (o.crumbs ? '<nav class="ui-crumbs" aria-label="Breadcrumb">' + o.crumbs + '</nav>' : '') +
      '<h2>' + escHtml(o.title || '') + '</h2>' +
      (o.sub ? '<div class="ui-phead-sub">' + escHtml(o.sub) + '</div>' : '') + '</div>' +
      (o.actions ? '<div class="ui-phead-actions">' + o.actions + '</div>' : '') + '</div>';
  }

  function uiToolbar(inner, opts) {
    const o = opts || {};
    return '<div class="ui-toolbar' + (o.standalone ? ' standalone' : '') + (o.wrap ? ' wrap' : '') +
      '" role="toolbar"' + attr('aria-label', o.label) + '>' + (inner || '') + '</div>';
  }

  function uiSegmented(items, opts) {
    const o = opts || {};
    const btns = (items || []).map((it) =>
      '<button type="button" data-value="' + escHtml(it.value) + '" aria-pressed="' +
      (it.pressed ? 'true' : 'false') + '"' + (it.disabled ? ' disabled' : '') + '>' +
      escHtml(it.label) + '</button>').join('');
    return '<div class="ui-seg" role="group"' + attr('aria-label', o.label) + '>' + btns + '</div>';
  }

  function uiSearch(opts) {
    const o = opts || {};
    return '<div class="ui-search">' + iconHtml('search') +
      '<input type="search"' + attr('id', o.id) + attr('aria-label', o.label || 'Search') +
      attr('placeholder', o.placeholder) + attr('value', o.value) + ' autocomplete="off"></div>';
  }

  function uiField(opts) {
    const o = opts || {};
    const helpId = o.help && o.id ? o.id + '-help' : null;
    const errId = o.error && o.id ? o.id + '-error' : null;
    // Wire help/error to the control so they are announced, not just shown.
    let control = o.control || '';
    const describedBy = [helpId, errId].filter(Boolean).join(' ');
    if (describedBy && control && control.indexOf('aria-describedby') < 0) {
      control = control.replace(/<(input|select|textarea)\b/i,
        '<$1 aria-describedby="' + describedBy + '"');
    }
    if (o.error && control && control.indexOf('aria-invalid') < 0) {
      control = control.replace(/<(input|select|textarea)\b/i, '<$1 aria-invalid="true"');
    }
    return '<div class="ui-field">' +
      (o.label ? '<label' + attr('for', o.id) + '>' + escHtml(o.label) + '</label>' : '') +
      control +
      (o.help ? '<span class="ui-help"' + attr('id', helpId) + '>' + escHtml(o.help) + '</span>' : '') +
      (o.error ? '<span class="ui-field-error" role="alert"' + attr('id', errId) + '>' + escHtml(o.error) + '</span>' : '') +
      '</div>';
  }

  function uiSwitchField(opts) {
    const o = opts || {};
    return '<label class="ui-switch"><input type="checkbox"' + attr('id', o.id) +
      (o.checked ? ' checked' : '') + (o.disabled ? ' disabled' : '') + '> ' +
      escHtml(o.label || '') + '</label>' +
      (o.help ? '<span class="ui-help">' + escHtml(o.help) + '</span>' : '');
  }

  function uiTableWrap(tableHtml, opts) {
    const o = opts || {};
    return '<div class="ui-table-wrap' + (o.flush ? ' flush' : '') + (o.stickyFirst ? ' sticky-first' : '') +
      '" tabindex="0" role="region" aria-label="' + escHtml(o.label || 'Table, scrollable') + '">' +
      (tableHtml || '') + '</div>';
  }

  // Compact for scanning, exact on demand (title/exact mode) — never a
  // rounded number with no way to see the real one.
  function fmtCompact(n) {
    const v = Number(n);
    if (!Number.isFinite(v)) return '—';
    const abs = Math.abs(v);
    if (abs >= 1e9) return (v / 1e9).toFixed(abs >= 1e10 ? 1 : 2).replace(/\.?0+$/, '') + 'B';
    if (abs >= 1e6) return (v / 1e6).toFixed(abs >= 1e7 ? 1 : 2).replace(/\.?0+$/, '') + 'M';
    if (abs >= 1e3) return (v / 1e3).toFixed(abs >= 1e4 ? 1 : 2).replace(/\.?0+$/, '') + 'k';
    return String(Math.round(v));
  }
  const fmtExact = (n) => {
    const v = Number(n);
    return Number.isFinite(v) ? v.toLocaleString('en-US') : '—';
  };
  const fmtPct = (x, digits) => {
    const v = Number(x);
    return Number.isFinite(v) ? v.toFixed(digits == null ? 1 : digits) + '%' : '—';
  };


  // Model type/capability tags: catalog metadata first, name heuristics
  // second and always labelled inferred so a guess never poses as fact.
  function modelTags(meta, idHint) {
    const m = meta && typeof meta === 'object' ? meta : {};
    const caps = m.capabilities && typeof m.capabilities === 'object' ? m.capabilities : {};
    const id = String(m.id || m.model || idHint || '').toLowerCase();
    const tags = []; const seen = new Set();
    const add = (label, inferred) => { if (!seen.has(label)) { seen.add(label); tags.push({ label, inferred: !!inferred }); } };
    const list = (x) => (Array.isArray(x) ? x : []).map((v) => String(v || '').toLowerCase());
    const input = [...list(m.input), ...list(caps.input), ...list(m.inputModalities), ...list(caps.inputModalities)];
    const output = [...list(m.output), ...list(caps.output), ...list(m.outputModalities), ...list(caps.outputModalities)];
    const words = [m.type, m.kind, m.category, caps.type, caps.kind,
      ...list(m.modalities), ...list(m.tags), ...list(caps.tags)]
      .map((x) => String(x || '').toLowerCase());
    const has = (...xs) => xs.some((x) => words.includes(x));
    const inHas = (...xs) => xs.some((x) => input.includes(x));
    const outHas = (...xs) => xs.some((x) => output.includes(x));
    if (inHas('image') || m.supportsVision || caps.supportsVision || has('vision','image-to-text','image-understanding')) add('Vision');
    if (outHas('image') || has('image-generation','text-to-image','image-gen')) add('Image generation');
    if (inHas('audio') || has('stt','speech-to-text','transcription','audio-understanding')) add('Transcription');
    if (outHas('audio') || has('tts','text-to-speech','speech-synthesis')) add('Speech');
    if (inHas('video') || has('video-understanding','video-to-text')) add('Video');
    if (outHas('video') || has('text-to-video','video-generation')) add('Video generation');
    if (inHas('pdf') || m.supportsPdf || caps.supportsPdf) add('PDF');
    if (outHas('embedding','embeddings') || has('embedding','embeddings','embed')) add('Embeddings');
    if (outHas('rerank','reranking') || has('rerank','reranker')) add('Rerank');
    if (outHas('music') || has('music','music-generation')) add('Music');
    if (outHas('search') || has('search','websearch','web-search')) add('Search');
    if (m.supportsReasoning || m.reasoning || m.supportsThinking || caps.supportsReasoning || caps.supportsThinking) add('Reasoning');
    if (m.supportsTools || m.supports_tools || m.tools || caps.supportsTools || caps.supports_tools || caps.tools || has('tools','tool-use','function-calling')) add('Tools');
    if (m.supportsStructuredOutput || m.supports_structured_output || caps.supportsStructuredOutput || caps.supports_structured_output) add('Structured output');
    const kind = String(caps.kind || m.kind || '').toLowerCase();
    const KIND_LABEL = { chat:'Chat', decision:'Decision', extraction:'Extraction',
      moderation:'Moderation', 'image-to-text':'Image-to-text', embedding:'Embeddings',
      rerank:'Rerank', 'text-to-image':'Image generation' };
    if (KIND_LABEL[kind]) add(KIND_LABEL[kind]);
    // Chat is a stated kind or text output — never minted from text
    // input alone (clef/clairic take text in, they are not chat), and
    // a stated non-chat kind wins over any modality guess.
    else if (!kind && (has('chat','llm') || outHas('text'))) add('Chat');
    if (has('code','coding')) add('Code');
    const guess = (re, label) => { if (!seen.has(label) && re.test(id)) add(label, true); };
    guess(/embed|bge-|e5-|gte-|nomic|voyage|jina-embed/, 'Embeddings');
    guess(/rerank/, 'Rerank');
    guess(/whisper|transcri|speech-to-text|stt[-_/]/, 'Transcription');
    guess(/tts|text-to-speech|voice|eleven|kokoro|orpheus/, 'Speech');
    guess(/dall-e|gpt-image|imagen|flux|stable-diffusion|sdxl|midjourney|image-gen/, 'Image generation');
    guess(/vision|vl[-_/]|llava|pixtral|maverick|image-to-text/, 'Vision');
    guess(/veo|sora|kling|runway|video-gen|wan[-_/]/, 'Video generation');
    guess(/suno|music/, 'Music');
    guess(/search|sonar|perplexity|brave|tavily/, 'Search');
    guess(/reason|thinking|qwq|deepseek-r1|(^|[-_/])o[134]([-_/]|$)|opus/, 'Reasoning');
    guess(/coder|codex|codestral|code[-_/]/, 'Code');
    // No metadata, no tag: an unknown kind stays unknown instead of
    // a guessed Chat (inferred) posing as a type.
    return tags;
  }
  const modelTagLabel = (meta, idHint) =>
    modelTags(meta, idHint).map((t) => t.inferred ? t.label + ' (inferred)' : t.label).join(' · ');
  window.modelTags = modelTags;
  window.modelTagLabel = modelTagLabel;


  // Windowing twin of kit.js usePaged/Pager for classic pages: slice one
  // page of rows for the DOM and render the shared pager. Buttons carry
  // data-pager="prev|next"; the page wires one delegated click handler.
  function uiWindow(rows, page, size) {
    const total = rows ? rows.length : 0;
    const pages = Math.max(1, Math.ceil(total / size));
    const cur = Math.min(Math.max(0, page || 0), pages - 1);
    return { rows: rows ? rows.slice(cur * size, cur * size + size) : [],
      page: cur, pages, total,
      from: total ? cur * size + 1 : 0, to: Math.min(total, cur * size + size) };
  }
  function uiPager(win, label) {
    if (!win || win.pages <= 1) return '';
    return '<nav class="ui-pager" aria-label="' + escHtml(label || 'Pages') + '">' +
      '<span class="ui-pager-range" aria-live="polite">' + fmtExact(win.from) + '–' +
        fmtExact(win.to) + ' of ' + fmtExact(win.total) + '</span>' +
      '<button type="button" class="ui-btn ghost sm" data-pager="prev"' +
        (win.page <= 0 ? ' disabled' : '') + '>Previous</button>' +
      '<span>Page ' + (win.page + 1) + ' of ' + win.pages + '</span>' +
      '<button type="button" class="ui-btn ghost sm" data-pager="next"' +
        (win.page >= win.pages - 1 ? ' disabled' : '') + '>Next</button></nav>';
  }


  // Inline destructive confirm: first click arms the button itself (red
  // "Confirm delete"), second click within 4s runs the action, timeout or
  // blur disarms. No native popups anywhere in the dashboard.
  window.uiArmConfirm = function (btn, label) {
    if (!btn) return true;
    if (btn.dataset.armed === '1') {
      clearTimeout(Number(btn.dataset.armTimer) || 0);
      delete btn.dataset.armed; delete btn.dataset.armTimer;
      btn.classList.remove('ui-armed');
      if (btn.dataset.armHtml != null) { btn.innerHTML = btn.dataset.armHtml; delete btn.dataset.armHtml; }
      if (btn.dataset.armLabel != null) { btn.setAttribute('aria-label', btn.dataset.armLabel); delete btn.dataset.armLabel; }
      if (btn._armKeyOff) { btn._armKeyOff(); delete btn._armKeyOff; }
      return true;
    }
    btn.dataset.armed = '1';
    btn.dataset.armHtml = btn.innerHTML;
    btn.dataset.armLabel = btn.getAttribute('aria-label') || '';
    btn.classList.add('ui-armed');
    btn.textContent = label || 'Confirm delete';
    // Keep the original named label ("Delete key — alpha…") in the armed
    // state: a bare "Confirm delete" does not say what is being deleted.
    const named = btn.dataset.armLabel
      ? (label || 'Confirm delete') + ' — ' + btn.dataset.armLabel
      : (label || 'Confirm delete');
    btn.setAttribute('aria-label', named + ' — click again to confirm');
    announce(named + ' — click again within 4 seconds to confirm, or it cancels.', true);
    const disarm = () => {
      if (btn.dataset.armed !== '1') return;
      delete btn.dataset.armed; delete btn.dataset.armTimer;
      btn.classList.remove('ui-armed');
      if (btn.dataset.armHtml != null) { btn.innerHTML = btn.dataset.armHtml; delete btn.dataset.armHtml; }
      if (btn.dataset.armLabel != null) { btn.setAttribute('aria-label', btn.dataset.armLabel); delete btn.dataset.armLabel; }
      document.removeEventListener('keydown', onArmKey, true);
    };
    const onArmKey = (e) => {
      if (e.key === 'Escape' && btn.dataset.armed === '1') {
        e.preventDefault(); e.stopPropagation(); disarm();
      }
    };
    document.addEventListener('keydown', onArmKey, true);
    btn._armKeyOff = () => document.removeEventListener('keydown', onArmKey, true);
    btn.dataset.armTimer = String(setTimeout(disarm, 4000));
    btn.addEventListener('blur', () => setTimeout(disarm, 150), { once: true });
    return false;
  };

  // Non-destructive confirmations use the shared modal, never window.confirm.
  window.uiConfirmDialog = function (title, text, actionLabel) {
    return new Promise((resolve) => {
      let settled = false;
      const done = (v) => { if (!settled) { settled = true; resolve(v); } };
      openDialog({ kind: 'modal', title: title || 'Confirm',
        body: '<p class="ui-small">' + escHtml(text || '') + '</p>',
        foot: '<button type="button" class="ui-btn ghost" data-confirm="cancel">Cancel</button>' +
          '<button type="button" class="ui-btn danger" data-confirm="ok">' + escHtml(actionLabel || 'Confirm') + '</button>',
        initialFocus: '[data-confirm="cancel"]',
        onClose: () => done(false),
        mount: (rootEl) => {
          rootEl.querySelector('[data-confirm="cancel"]').addEventListener('click', closeDialog);
          rootEl.querySelector('[data-confirm="ok"]').addEventListener('click', () => { done(true); closeDialog(); });
        } });
    });
  };

  window.ui = {
    btn: uiBtn, badge: uiBadge, kpi: uiKpi, compactStat: uiCompactStat,
    shareBar: uiShareBar, card: uiCard, pageHead: uiPageHead,
    toolbar: uiToolbar, segmented: uiSegmented, search: uiSearch,
    field: uiField, switchField: uiSwitchField, tableWrap: uiTableWrap,
    fmtCompact, fmtExact, fmtPct, esc: escHtml, icon: iconHtml, modelTags, modelTagLabel,
    window: uiWindow, pager: uiPager,
  };

  window.uiPrimitives = {
    openDrawer: (opts) => openDialog({ ...(opts || {}), kind: 'drawer' }),
    openModal: (opts) => openDialog({ ...(opts || {}), kind: 'modal' }),
    closeDialog,
    announce,
    toast: uiToast,
    stateLoading,
    stateEmpty,
    stateError,
  };

  // Preact pages are ES modules: a module has its own scope, so it cannot see
  // the classic script's top-level `PAGES` binding. Export the two things a
  // module needs, and let a module register through one call that re-renders if
  // its page is already on screen.
  window.PAGES = PAGES;
  window.registerPage = function (id, page) {
    PAGES[id] = page;
    if (window.__pageRegistered) window.__pageRegistered(id);
    try {
      if (typeof CURRENT_PAGE === 'string' && CURRENT_PAGE === id && typeof setPage === 'function') {
        setPage(id, { sync: false });
      }
    } catch (e) {
      console.error('registerPage re-render failed for', id, e);
    }
  };


  // ── boot / session guards ─────────────────────────────────────────────
  // app.js owns showLogin(); this watcher is the safety net for the two
  // states it does not clean up: (1) the 8s watchdog card must disappear
  // once boot eventually succeeds, and (2) when the login screen appears
  // (401 / logout) no dialog, select list or legacy modal may stay painted
  // over it — a revealed secret must not outlive the session. Keys dialogs
  // register their own purge (window.__keysPurgeSecrets) because only
  // keys.js can restore its overflow/focus bookkeeping.
  function syncBootGuards() {
    const shown = (id) => {
      const el = document.getElementById(id);
      return !!el && getComputedStyle(el).display !== 'none';
    };
    const login = shown('login-screen');
    if (login || shown('app')) {
      const err = document.getElementById('boot-error');
      if (err && err.style.display !== 'none') err.style.display = 'none';
    }
    if (login) {
      while (dialogStack.length) closeDialog();
      if (window.uiCloseSelects) window.uiCloseSelects();
      if (window.__keysPurgeSecrets) { try { window.__keysPurgeSecrets(); } catch (e) { /* noop */ } }
      const legacy = document.getElementById('modal');
      if (legacy && legacy.style.display !== 'none') legacy.style.display = 'none';
      if (document.documentElement.style.overflow === 'hidden'
          && !overlayStack.length) document.documentElement.style.overflow = '';
    }
  }
  window.uiSyncBootGuards = syncBootGuards;
  // SPA navigation (app.js setPage) closes body-appended dialogs so they
  // cannot float orphaned over the next page.
  window.uiCloseDialogs = () => { while (dialogStack.length) closeDialog(); };
  ['login-screen', 'app', 'boot-error'].forEach((id) => {
    const el = document.getElementById(id);
    if (el) new MutationObserver(syncBootGuards)
      .observe(el, { attributes: true, attributeFilter: ['style', 'class'] });
  });
  // Back/Forward must not leave a boot dialog floating over the page the
  // history landed on (dialogs do not push history entries of their own).
  window.addEventListener('popstate', () => {
    while (dialogStack.length) closeDialog();
    if (window.uiCloseSelects) window.uiCloseSelects();
  });

  // ── custom select dropdowns (design system, everywhere) ────────────────
  // Native <select> popups cannot be styled and clash with the charcoal/
  // copper system, so every select is enhanced in place: the native element
  // stays in the DOM (value, change events, form semantics untouched) and a
  // styled button + listbox drives it. Works for classic and Preact pages.
  let cselectSeq = 0;
  const cselectClosers = new Set();
  const cselectTracked = new Set();
  // Page navigation replaces #page wholesale; sweep selects that are no
  // longer connected, disconnecting their observers and closing any list
  // they left open on <body>.
  function pruneCselects() {
    for (const entry of [...cselectTracked]) {
      if (entry.sel.isConnected) continue;
      entry.observer.disconnect();
      try { entry.close(); } catch (e) { /* already gone */ }
      cselectTracked.delete(entry);
    }
  }
  // Dialog close / login / popstate purge any open select list: it lives on
  // <body>, so removing its dialog would otherwise orphan it on screen.
  window.uiCloseSelects = () => { [...cselectClosers].forEach((fn) => fn()); };
  function enhanceSelect(sel) {
    if (!sel || sel.dataset.uiCselect || sel.multiple || sel.size > 1) return;
    sel.dataset.uiCselect = '1';
    const wrap = document.createElement('span');
    wrap.className = 'ui-cselect';
    sel.parentNode.insertBefore(wrap, sel);
    wrap.appendChild(sel);
    sel.classList.add('ui-cselect-native');
    sel.setAttribute('aria-hidden', 'true');
    sel.tabIndex = -1;
    const btn = document.createElement('button');
    btn.type = 'button';
    btn.className = 'ui-cselect-btn';
    btn.setAttribute('aria-haspopup', 'listbox');
    btn.setAttribute('aria-expanded', 'false');
    // The button's accessible name must carry the current value too:
    // aria-label="Provider" alone hides which provider is selected
    // (the visible text is overridden by the label). sync() composes
    // "Provider: OpenAI" and re-reads the label each time, so a label
    // added/changed after enhancement is picked up.
    const text = document.createElement('span');
    text.className = 'ui-cselect-text';
    const chev = document.createElement('span');
    chev.className = 'material-symbols-outlined ui-cselect-chev';
    chev.setAttribute('aria-hidden', 'true');
    chev.textContent = 'expand_more';
    btn.append(text, chev);
    wrap.appendChild(btn);
    let list = null;
    let listOverlay = null;
    const sync = () => {
      const opt = sel.options[sel.selectedIndex];
      const value = opt ? opt.textContent.trim() : '';
      text.textContent = value;
      const base = String(sel.getAttribute('aria-label') ||
        (sel.id && document.querySelector('label[for="' + sel.id + '"]') || {}).textContent || '')
        .replace(/\s+/g, ' ').trim();
      if (base) btn.setAttribute('aria-label', value ? base + ': ' + value : base);
      else btn.removeAttribute('aria-label');
      btn.disabled = sel.disabled;
      wrap.classList.toggle('is-disabled', sel.disabled);
    };
    const close = () => {
      if (list) { list.remove(); list = null; }
      if (listOverlay) { listOverlay.release(); listOverlay = null; }
      cselectClosers.delete(close);
      btn.setAttribute('aria-expanded', 'false');
      document.removeEventListener('pointerdown', onDoc, true);
    };
    const onDoc = (e) => { if (!wrap.contains(e.target) && !(list && list.contains(e.target))) close(); };
    const choose = (i) => {
      const opt = sel.options[i];
      if (!opt || opt.disabled) return;
      sel.selectedIndex = i;
      sel.dispatchEvent(new Event('input', { bubbles: true }));
      sel.dispatchEvent(new Event('change', { bubbles: true }));
      sync(); close(); btn.focus();
    };
    const open = () => {
      if (sel.disabled) return;
      if (list) { close(); return; }
      list = document.createElement('div');
      list.className = 'ui-cselect-list';
      list.setAttribute('role', 'listbox');
      list.id = 'ui-cselect-' + (++cselectSeq);
      btn.setAttribute('aria-controls', list.id);
      [...sel.options].forEach((opt, i) => {
        const item = document.createElement('button');
        item.type = 'button';
        item.className = 'ui-cselect-item' + (i === sel.selectedIndex ? ' is-selected' : '');
        item.setAttribute('role', 'option');
        item.setAttribute('aria-selected', String(i === sel.selectedIndex));
        item.disabled = opt.disabled;
        item.textContent = opt.textContent.trim();
        item.addEventListener('click', () => choose(i));
        list.appendChild(item);
      });
      document.body.appendChild(list);
      // Register in the overlay stack: Escape/Tab then belong to the list,
      // not to a dialog underneath it, and paint order follows open order.
      listOverlay = window.uiOverlay.push(list, 'popover');
      cselectClosers.add(close);
      const r = btn.getBoundingClientRect();
      list.style.left = Math.max(8, Math.min(r.left, innerWidth - r.width - 8)) + 'px';
      list.style.minWidth = r.width + 'px';
      const below = innerHeight - r.bottom;
      if (below < 220 && r.top > below) {
        list.style.bottom = (innerHeight - r.top + 4) + 'px';
        list.style.maxHeight = Math.min(320, r.top - 12) + 'px';
      } else {
        list.style.top = (r.bottom + 4) + 'px';
        list.style.maxHeight = Math.min(320, below - 12) + 'px';
      }
      btn.setAttribute('aria-expanded', 'true');
      document.addEventListener('pointerdown', onDoc, true);
      const cur = list.querySelector('.is-selected') || list.firstElementChild;
      if (cur) { cur.focus(); cur.scrollIntoView({ block: 'nearest' }); }
      list.addEventListener('keydown', (e) => {
        const items = [...list.querySelectorAll('.ui-cselect-item:not([disabled])')];
        const i = items.indexOf(document.activeElement);
        if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); close(); btn.focus(); }
        else if (e.key === 'Tab') { close(); btn.focus(); }
        else if (e.key === 'ArrowDown') { e.preventDefault(); (items[i + 1] || items[0]).focus(); }
        else if (e.key === 'ArrowUp') { e.preventDefault(); (items[i - 1] || items[items.length - 1]).focus(); }
        else if (e.key === 'Home') { e.preventDefault(); items[0].focus(); }
        else if (e.key === 'End') { e.preventDefault(); items[items.length - 1].focus(); }
        else if (e.key.length === 1) {
          const hit = items.find((x) => x.textContent.trim().toLowerCase().startsWith(e.key.toLowerCase()));
          if (hit) hit.focus();
        }
      });
    };
    btn.addEventListener('click', open);
    btn.addEventListener('keydown', (e) => {
      if (e.key === 'ArrowDown' || e.key === 'ArrowUp') { e.preventDefault(); open(); }
    });
    sel.addEventListener('change', sync);
    // Tracked so the observer can be disconnected when the select leaves
    // the DOM; an untracked observer retained every select (and its
    // closure) from every page visit forever.
    const observer = new MutationObserver(sync);
    observer.observe(sel, { childList: true, attributes: true,
      attributeFilter: ['disabled', 'aria-label'] });
    cselectTracked.add({ sel, observer, close });
    sync();
  }
  function enhanceSelects(root) {
    (root || document).querySelectorAll('select').forEach(enhanceSelect);
  }
  window.uiEnhanceSelects = enhanceSelects;
  new MutationObserver((muts) => {
    for (const m of muts) for (const n of m.addedNodes) {
      if (n.nodeType !== 1) continue;
      if (n.tagName === 'SELECT') enhanceSelect(n);
      else if (n.querySelectorAll) enhanceSelects(n);
    }
    pruneCselects();
  }).observe(document.documentElement, { childList: true, subtree: true });
  if (document.readyState === 'loading')
    document.addEventListener('DOMContentLoaded', () => enhanceSelects());
  else enhanceSelects();

  function redispatch() {
    try {
      if (typeof setPage === 'function' && typeof CURRENT_PAGE === 'string') {
        setPage(CURRENT_PAGE, { sync: false });
      }
    } catch (e) {
      console.error('ui boot re-dispatch failed', e);
    }
  }
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', redispatch);
  else redispatch();
})();

// Icon-font ligatures ("push_pin", "toggle_on") are pictures, not words:
// hide every one from assistive tech, including pages that hand-roll the
// span without aria-hidden. Sweep on DOM changes; attribute writes do
// not retrigger the childList observer.
(function hideIconLigatures() {
  const sweep = (rootEl) => {
    if (!rootEl || !rootEl.querySelectorAll) return;
    rootEl.querySelectorAll('.material-symbols-outlined:not([aria-hidden])')
      .forEach((el) => el.setAttribute('aria-hidden', 'true'));
  };
  sweep(document);
  new MutationObserver((records) => {
    for (const r of records) {
      for (const n of r.addedNodes) {
        if (n.nodeType !== 1) continue;
        if (n.classList && n.classList.contains('material-symbols-outlined')) {
          n.setAttribute('aria-hidden', 'true');
        }
        sweep(n);
      }
    }
  }).observe(document.body, { childList: true, subtree: true });
})();
