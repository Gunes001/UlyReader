/* UlyReader frontend: single-page reading surface.
   Trusted app JS; book content is sanitized HTML inserted into a shadow root.
   The page viewport is a clipped, programmatic multicol scroller stepped by scrollLeft. */

import { computePageMetrics } from './page-geometry.js';
import { highlightCodeBlocks } from './code-highlight.js';

const RESIZE_SETTLE_MS = 90;
const INDICATOR_MS = 1500;
/* #page-indicator height: 11px line-height 1 + 4px vertical padding each side
   (keep in sync with the #page-indicator rule in index.html). */
const INDICATOR_HEIGHT_PX = 19;
const FOCUS_SURROUND = '#12110F';
const FONT_FAMILIES = { wenkai: 'Uly WenKai', 'source-serif': 'Uly Source Serif' };
const LATIN_SPAN_CLASS = 'ul-latin';
const CJK_TEXT_RE = /[\u2E80-\u9FFF\uF900-\uFAFF\uFE30-\uFE4F\uFF00-\uFFEF\u{20000}-\u{2FA1F}]/u;
const LATIN_ALNUM_RE = /[A-Za-z0-9\u00C0-\u024F\u1E00-\u1EFF]/;
const LATIN_SKIP_TAGS = new Set(['PRE', 'CODE', 'KBD', 'SAMP', 'RT', 'RP', 'SCRIPT', 'STYLE', 'TEXTAREA']);
const DEFAULT_OVERRIDES = {
  font: false,
  line_height: false,
  paragraph_gap: false,
  paragraph_indent: false,
  text_align: false,
  letter_spacing: false,
};
const DEFAULT_SETTINGS = {
  font: 'songti',
  font_size_px: 20,
  line_height: 1.9,
  paragraph_gap_em: 0.6,
  letter_spacing_em: 0.03,
  background: 'warm',
  color_mode: 'publisher',
  paragraph_indent_em: null,
  text_align: null,
  typography_overrides: { ...DEFAULT_OVERRIDES },
};
function mergeSettings(raw) {
  const src = raw || {};
  return {
    ...DEFAULT_SETTINGS,
    ...src,
    typography_overrides: {
      ...DEFAULT_OVERRIDES,
      ...(src.typography_overrides || {}),
    },
  };
}

const bookRoot = document.getElementById('book-root');
const indicator = document.getElementById('page-indicator');
const overlay = document.getElementById('overlay');
const homeView = document.getElementById('home-view');
const errorView = document.getElementById('error-view');
const overlayTitle = document.getElementById('overlay-title');
const overlayText = document.getElementById('overlay-text');
const overlayHint = document.getElementById('overlay-hint');
const openBtn = document.getElementById('open-btn');
const errorOpenBtn = document.getElementById('error-open-btn');
const recentList = document.getElementById('recent-list');
const recentNote = document.getElementById('recent-note');
const favoriteZone = document.getElementById('favorite-zone');
const favoriteList = document.getElementById('favorite-list');
const favoriteNote = document.getElementById('favorite-note');
const favoriteDropTitle = document.getElementById('favorite-drop-title');
const favoriteDropHint = document.getElementById('favorite-drop-hint');
const homeToast = document.getElementById('home-toast');
const tocToggle = document.getElementById('toc-toggle');
const checkReport = document.getElementById('check-report');
const checkReportBackdrop = document.getElementById('check-report-backdrop');
const checkReportBody = document.getElementById('check-report-body');
const checkReportClose = document.getElementById('check-report-close');
const checkReportTitle = document.getElementById('check-report-title');
const saveEpub3Btn = document.getElementById('save-epub3-btn');
const saveOptions = document.getElementById('save-options');
const saveOptionsBackdrop = document.getElementById('save-options-backdrop');
const saveOptionsClose = document.getElementById('save-options-close');
const saveOptionsCancel = document.getElementById('save-options-cancel');
const saveOptionsConfirm = document.getElementById('save-options-confirm');
const saveOptionsPreset = document.getElementById('save-options-preset');
const saveOptInline = document.getElementById('save-opt-inline');
const saveOptLegacy = document.getElementById('save-opt-legacy');
const saveOptEmbedded = document.getElementById('save-opt-embedded');
const saveOptCss = document.getElementById('save-opt-css');
const saveOptAlt = document.getElementById('save-opt-alt');
const saveOptMath = document.getElementById('save-opt-math');
const saveOptRemoteLinks = document.getElementById('save-opt-remote-links');
const saveOptNcx = document.getElementById('save-opt-ncx');
const printBtn = document.getElementById('print-btn');
const tocPanel = document.getElementById('toc-panel');
const tocBackdrop = document.getElementById('toc-backdrop');
const tocClose = document.getElementById('toc-close');
const tocFilter = document.getElementById('toc-filter');
const tocList = document.getElementById('toc-list');
const txtTocSettings = document.getElementById('txt-toc-settings');
const txtTocToggle = document.getElementById('txt-toc-toggle');
const txtTocToggleLabel = document.getElementById('txt-toc-toggle-label');
const txtTocRule = document.getElementById('txt-toc-rule');
const txtTocRegex = document.getElementById('txt-toc-regex');
const txtTocMin = document.getElementById('txt-toc-min');
const txtTocMax = document.getElementById('txt-toc-max');
const txtTocPreview = document.getElementById('txt-toc-preview');
const txtTocApply = document.getElementById('txt-toc-apply');
const txtTocStatus = document.getElementById('txt-toc-status');
const settingsEl = document.getElementById('settings');
const settingsClose = document.getElementById('settings-close');
const settingsBackdrop = document.getElementById('settings-backdrop');
const settingsReset = document.getElementById('settings-reset');
const fontSelect = document.getElementById('set-font');
const sizeInput = document.getElementById('set-size');
const lineInput = document.getElementById('set-line');
const gapInput = document.getElementById('set-gap');
const trackInput = document.getElementById('set-track');
const colorModeSelect = document.getElementById('set-color-mode');
const outSize = document.getElementById('out-size');
const outLine = document.getElementById('out-line');
const outGap = document.getElementById('out-gap');
const outTrack = document.getElementById('out-track');
const bgContainer = document.getElementById('set-bg');

const state = {
  generation: 0,
  bookId: null,
  focusMode: false,
  section: null,
  sectionCount: 0,
  toc: [],
  tocOpen: false,
  tocQuery: '',
  currentFragment: null,
  format: '',
  isPdf: false,
  pdfPageLayout: null,
  fixedPageLayout: null,
  pages: 1,
  page: 0,
  // Per-column occupancy for the current section: true means the page has
  // visible content. Blank pages (empty sections, stray column breaks,
  // pagination overshoot) are skipped during navigation and initial landing.
  pageOccupancy: [],
  loadDirection: 0,
  blankSkipVisited: null,
  pageWidth: 0,
  pageHeight: 0,
  contentWidth: 0,
  contentHeight: 0,
  gap: 0,
  step: 1,
  theme: null,
  typographyPlan: null,
  fontSize: 20,
  effectiveFontSize: 20,
  shadow: null,
  readerEl: null,
  sheetEl: null,
  pageEl: null,
  flowEl: null,
  publisherStyle: null,
  readerReady: null,
  currentSectionReady: false,
  loadingSection: false,
  resizeTimer: 0,
  resizePending: false,
  resizeAnchor: null,
  indicatorTimer: 0,
  reportTimer: 0,
  loadedImages: new Set(),
  inflightImages: new Set(),
  failedImages: new Set(),
  imageEls: [],
  imageIndex: new Map(),
  pdfPrefetch: null,
  pdfPrefetchTimer: 0,
  requestSeq: 0,
  saveEpub3Pending: false,
  saveEpub3RequestId: 0,
  printPending: false,
  printRequestId: 0,
  tocRules: [],
  tocRule: '',
  tocRegex: '',
  tocMin: 100,
  tocMax: 50000,
  tocPreview: null,
  tocPreviewPending: false,
  tocPreviewRequestId: 0,
  tocApplyPending: false,
  tocApplyRequestId: 0,
  tocStatusText: '',
  tocStatusError: false,
  txtTocSettingsOpen: false,
  lastIndicatorText: '',
  // Settings / reading style
  settings: null,
  fonts: [],
  backgrounds: [],
  settingsOpen: false,
  pendingLayoutAnchor: null,
  layoutChangePending: false,
  locationHistory: [],
  jumpHintShown: false,
  layoutSettleTimer: 0,
  settingsDebounce: 0,
  // Fullscreen image inspection
  lightboxOpen: false,
  lightboxActual: false,
  lightboxReturnFocus: null,
  lightboxEl: null,
  lightboxImg: null,
  lightboxStage: null,
  lightboxCaption: null,
  lightboxToggle: null,
  lightboxClose: null,
  // Start-page library (recent + favorites)
  library: { recent: [], favorites: [] },
  pendingOpen: null,
  draggingBookId: null,
  libraryFocusAfterSnapshot: null,
  homeToastTimer: 0,
};

// ---------------------------------------------------------------------------
// Bridge
// ---------------------------------------------------------------------------

function send(msg) {
  try {
    window.ipc.postMessage(JSON.stringify(msg));
  } catch (err) {
    console.error('ipc send failed', err);
  }
}

window.addEventListener('error', (event) => {
  send({ type: 'debug_log', message: `error: ${event.message || ''} @${event.filename || ''}:${event.lineno || 0}:${event.colno || 0}` });
});
window.addEventListener('unhandledrejection', (event) => {
  send({ type: 'debug_log', message: `unhandledrejection: ${String(event.reason)}` });
});

window.__uly = {
  dispatch(msg) {
    handleHostMessage(msg).catch((err) => {
      console.error('dispatch failed', err);
      send({ type: 'debug_log', message: `dispatch failed: ${String(err && err.stack ? err.stack : err)}` });
      notify('发生内部错误');
    });
  },
};

async function handleHostMessage(msg) {
  if (!msg || typeof msg.type !== 'string') return;
  switch (msg.type) {
    case 'book_opened':
      await onBookOpened(msg);
      break;
    case 'open_failed':
      onOpenFailed(msg);
      break;
    case 'library_snapshot':
      onLibrarySnapshot(msg);
      break;
    case 'library_notice':
      onLibraryNotice(msg);
      break;
    case 'book_closed':
      onBookClosed(msg);
      break;
    case 'section_ready':
      await onSectionReady(msg);
      break;
    case 'section_failed':
      onSectionFailed(msg);
      break;
    case 'resources_ready':
      onResourcesReady(msg);
      break;
    case 'section_probed':
      onSectionProbed(msg);
      break;
    case 'settings_snapshot':
      onSettingsSnapshot(msg);
      break;
    case 'theme_changed':
      await onThemeChanged(msg);
      break;
    case 'focus_mode_changed':
      applyFocusModeState(msg.enabled);
      break;
    case 'open_settings':
      openSettings();
      break;
    case 'epub_check_started':
      notify('正在检查 EPUB…');
      break;
    case 'epub_check_report':
      showCheckReport(msg.report);
      break;
    case 'epub_check_failed':
      showCheckReportError(msg.error);
      break;
    case 'save_epub3_options':
      requestSaveEpub3();
      break;
    case 'save_epub3_done':
      onSaveEpub3Done(msg);
      break;
    case 'save_epub3_failed':
      onSaveEpub3Failed(msg);
      break;
    case 'save_epub3_cancelled':
      onSaveEpub3Cancelled(msg);
      break;
    case 'print_request':
      requestPrint();
      break;
    case 'print_done':
      onPrintDone(msg);
      break;
    case 'print_failed':
      onPrintFailed(msg);
      break;
    case 'toc_preview':
      onTocPreview(msg);
      break;
    case 'toc_preview_failed':
      onTocPreviewFailed(msg);
      break;
    case 'toc_applied':
      await onTocApplied(msg);
      break;
    case 'toc_apply_failed':
      onTocApplyFailed(msg);
      break;
    default:
      break;
  }
}

// ---------------------------------------------------------------------------
// UI helpers
// ---------------------------------------------------------------------------

function showOverlay(title, text, hint) {
  overlayTitle.textContent = title;
  overlayText.textContent = text;
  if (typeof hint === 'string') overlayHint.textContent = hint;
  errorOpenBtn.textContent = '打开文件…';
  homeView.classList.add('hidden');
  errorView.classList.remove('hidden');
  overlay.classList.remove('hidden');
  hideHomeToast();
}

function hideOverlay() {
  overlay.classList.add('hidden');
  hideHomeToast();
}

function notify(text) {
  indicator.textContent = text;
  indicator.classList.add('is-visible');
  window.clearTimeout(state.indicatorTimer);
  state.indicatorTimer = window.setTimeout(() => indicator.classList.remove('is-visible'), INDICATOR_MS);
}

function pageCounter() {
  const occ = state.pageOccupancy || [];
  let total = 0;
  for (const hasContent of occ) if (hasContent) total += 1;
  if (total === 0) return { current: state.page + 1, total: Math.max(1, state.pages) };
  let current = 0;
  for (let i = 0; i <= state.page && i < occ.length; i++) {
    if (occ[i]) current += 1;
  }
  return { current: Math.max(1, current), total };
}

function updateIndicator() {
  if (!state.currentSectionReady) return;
  if (state.isPdf) {
    const total = Math.max(1, state.sectionCount || 1);
    const current = state.section == null ? state.page + 1 : state.section + 1;
    state.lastIndicatorText = `${Math.min(total, current)} / ${total}`;
  } else {
    const counter = pageCounter();
    state.lastIndicatorText = `${counter.current} / ${counter.total}`;
  }
  notify(state.lastIndicatorText);
}

function requestOpen() {
  state.requestSeq += 1;
  state.pendingOpen = { requestId: state.requestSeq, id: null, source: 'picker', focusKey: null };
  send({ type: 'open_book', request_id: state.requestSeq });
}

function normalizeToc(items) {
  if (!Array.isArray(items)) return [];
  const out = [];
  for (const item of items) {
    if (!item || typeof item !== 'object') continue;
    const section = Number(item.section);
    if (!Number.isFinite(section) || section < 0) continue;
    const title = typeof item.title === 'string' && item.title.trim() ? item.title.trim() : `章节 ${section + 1}`;
    const fragment = typeof item.fragment === 'string' && item.fragment.trim() ? item.fragment.trim() : null;
    const depth = Number.isFinite(Number(item.depth)) ? Math.max(0, Math.min(8, Number(item.depth))) : 0;
    out.push({ title, section, fragment, depth });
  }
  return out;
}

function isTxtFormat() {
  const fmt = String(state.format || '').toUpperCase();
  return fmt === 'TXT' || fmt === 'TEXT';
}

function supportsEpub3Save() {
  const fmt = String(state.format || '').toUpperCase();
  return fmt === 'EPUB' || fmt === 'TXT' || fmt === 'TEXT';
}

function updateTocToggleVisibility() {
  if (!tocToggle) return;
  const show = state.bookId != null && (state.toc.length > 0 || isTxtFormat());
  tocToggle.classList.toggle('visible', show);
  tocToggle.setAttribute('aria-expanded', state.tocOpen ? 'true' : 'false');
}

function updateSaveEpub3Visibility() {
  if (!saveEpub3Btn) return;
  const show = state.bookId != null && supportsEpub3Save();
  saveEpub3Btn.classList.toggle('visible', show);
  saveEpub3Btn.disabled = state.saveEpub3Pending;
  saveEpub3Btn.setAttribute('aria-busy', state.saveEpub3Pending ? 'true' : 'false');
}

function updatePrintVisibility() {
  if (!printBtn) return;
  const show = state.bookId != null;
  printBtn.classList.toggle('visible', show);
  const unavailable = state.loadingSection || !state.currentSectionReady;
  printBtn.disabled = state.printPending || unavailable;
  printBtn.setAttribute('aria-busy', state.printPending ? 'true' : 'false');
}

function normalizeTocRules(rules) {
  if (!Array.isArray(rules)) return [];
  const out = [];
  for (const rule of rules) {
    if (!rule || typeof rule !== 'object') continue;
    const id = typeof rule.id === 'string' ? rule.id.trim() : '';
    if (!id) continue;
    const name = typeof rule.name === 'string' && rule.name.trim() ? rule.name.trim() : id;
    const description = typeof rule.description === 'string' ? rule.description : '';
    const matchCount = Number.isFinite(Number(rule.match_count)) ? Math.max(0, Number(rule.match_count)) : 0;
    out.push({ id, name, description, match_count: matchCount });
  }
  return out;
}

function resetTocEditorState() {
  state.tocRules = [];
  state.tocRule = '';
  state.tocRegex = '';
  state.tocMin = 100;
  state.tocMax = 50000;
  state.tocPreview = null;
  state.tocPreviewPending = false;
  state.tocPreviewRequestId = 0;
  state.tocApplyPending = false;
  state.tocApplyRequestId = 0;
  state.tocStatusText = '';
  state.tocStatusError = false;
  state.txtTocSettingsOpen = false;
}

function setTocStatus(text, isError = false) {
  state.tocStatusText = typeof text === 'string' ? text : '';
  state.tocStatusError = Boolean(isError);
  if (!txtTocStatus) return;
  txtTocStatus.textContent = state.tocStatusText;
  txtTocStatus.classList.toggle('visible', Boolean(state.tocStatusText));
  txtTocStatus.classList.toggle('error', state.tocStatusError);
}

function populateTocRuleOptions() {
  if (!txtTocRule) return;
  txtTocRule.replaceChildren();
  const autoOpt = document.createElement('option');
  autoOpt.value = '';
  autoOpt.textContent = '自动识别（推荐）';
  txtTocRule.appendChild(autoOpt);
  for (const rule of state.tocRules) {
    const opt = document.createElement('option');
    opt.value = rule.id;
    const count = rule.match_count > 0 ? `（${rule.match_count}）` : '（0）';
    opt.textContent = `${rule.name}${count}`;
    if (rule.description) opt.title = rule.description;
    txtTocRule.appendChild(opt);
  }
  const customOpt = document.createElement('option');
  customOpt.value = 'custom';
  customOpt.textContent = '自定义正则';
  txtTocRule.appendChild(customOpt);
  const exists = Array.from(txtTocRule.options).some((opt) => opt.value === state.tocRule);
  if (!exists) state.tocRule = '';
  txtTocRule.value = state.tocRule;
}

function updateTxtTocEditorUi() {
  const show = state.bookId != null && isTxtFormat();
  const expanded = show && state.txtTocSettingsOpen;
  if (txtTocSettings) txtTocSettings.classList.toggle('hidden', !expanded);
  if (txtTocToggle) {
    txtTocToggle.classList.toggle('hidden', !show);
    txtTocToggle.setAttribute('aria-expanded', expanded ? 'true' : 'false');
    txtTocToggle.title = expanded ? '收起目录拆分设置' : '展开目录拆分设置';
  }
  if (txtTocToggleLabel) txtTocToggleLabel.textContent = expanded ? '收起设置' : '目录设置';
  if (!txtTocSettings || !show) return;
  populateTocRuleOptions();
  if (txtTocRegex) {
    txtTocRegex.value = state.tocRegex;
    txtTocRegex.disabled = state.tocRule !== 'custom' || state.tocPreviewPending || state.tocApplyPending;
  }
  if (txtTocMin) {
    txtTocMin.value = String(state.tocMin);
    txtTocMin.disabled = state.tocPreviewPending || state.tocApplyPending;
  }
  if (txtTocMax) {
    txtTocMax.value = String(state.tocMax);
    txtTocMax.disabled = state.tocPreviewPending || state.tocApplyPending;
  }
  if (txtTocRule) txtTocRule.disabled = state.tocPreviewPending || state.tocApplyPending;
  if (txtTocPreview) {
    txtTocPreview.disabled = state.tocPreviewPending || state.tocApplyPending;
    txtTocPreview.textContent = state.tocPreviewPending ? '预览中…' : '预览';
  }
  if (txtTocApply) {
    txtTocApply.disabled = state.tocApplyPending || state.tocPreviewPending;
    txtTocApply.textContent = state.tocApplyPending ? '应用中…' : '应用';
  }
  if (txtTocStatus) {
    txtTocStatus.textContent = state.tocStatusText || '';
    txtTocStatus.classList.toggle('visible', Boolean(state.tocStatusText));
    txtTocStatus.classList.toggle('error', Boolean(state.tocStatusError));
  }
}

function collectTocOptions() {
  const minRaw = Number(txtTocMin ? txtTocMin.value : state.tocMin);
  const maxRaw = Number(txtTocMax ? txtTocMax.value : state.tocMax);
  const min = Number.isFinite(minRaw) ? Math.max(0, Math.min(100000, Math.round(minRaw))) : state.tocMin;
  let max = Number.isFinite(maxRaw) ? Math.round(maxRaw) : state.tocMax;
  if (!Number.isFinite(max) || max === 0) max = 50000;
  max = Math.max(100, Math.min(10000000, max));
  state.tocMin = min;
  state.tocMax = max;
  return {
    rule: state.tocRule ? state.tocRule : null,
    custom_regex: state.tocRule === 'custom' ? (state.tocRegex || '') : null,
    min_chapter_chars: min,
    max_chapter_chars: max,
  };
}

function isCurrentTocMessage(msg, kind) {
  if (msg.generation != null && msg.generation !== state.generation) return false;
  if (msg.book_id != null && state.bookId != null && msg.book_id !== state.bookId) return false;
  const pending = kind === 'preview' ? state.tocPreviewPending : state.tocApplyPending;
  const reqId = kind === 'preview' ? state.tocPreviewRequestId : state.tocApplyRequestId;
  if (pending && msg.request_id != null && msg.request_id !== reqId) return false;
  if (!pending && msg.request_id != null && msg.request_id !== reqId) return false;
  return true;
}

function tocGenerationSummary(result) {
  if (!result || typeof result !== 'object') return '';
  const name = result.rule_name || result.rule_id || '未知规则';
  const chapters = Number(result.chapter_count) || 0;
  const sections = Number(result.section_count) || 0;
  const parts = [`规则：${name}`, `${chapters} 章 / ${sections} 节`];
  if (result.fallback_used) parts.push('自动分节');
  return parts.join(' · ');
}

function formatTocWarnings(warnings) {
  if (!Array.isArray(warnings) || !warnings.length) return '';
  return '\n' + warnings.map((w) => `提示：${w}`).join('\n');
}

function clearTocPreviewOnEdit() {
  if (!state.tocPreview && !state.tocStatusText) return;
  state.tocPreview = null;
  setTocStatus('');
  if (state.tocOpen) {
    renderTocList();
    syncTocActive(false);
  }
}

function requestTocPreview() {
  if (state.bookId == null || !isTxtFormat()) return;
  if (state.tocPreviewPending || state.tocApplyPending) return;
  const options = collectTocOptions();
  state.tocPreviewPending = true;
  state.requestSeq += 1;
  state.tocPreviewRequestId = state.requestSeq;
  setTocStatus('正在预览…');
  updateTxtTocEditorUi();
  send({
    type: 'preview_toc',
    request_id: state.tocPreviewRequestId,
    generation: state.generation,
    book_id: state.bookId,
    options,
  });
}

function requestTocApply() {
  if (state.bookId == null || !isTxtFormat()) return;
  if (state.tocPreviewPending || state.tocApplyPending) return;
  const options = collectTocOptions();
  state.tocApplyPending = true;
  state.requestSeq += 1;
  state.tocApplyRequestId = state.requestSeq;
  setTocStatus('正在应用目录…');
  updateTxtTocEditorUi();
  send({
    type: 'apply_toc',
    request_id: state.tocApplyRequestId,
    generation: state.generation,
    book_id: state.bookId,
    options,
    anchor_section: state.section != null ? state.section : null,
  });
}

function onTocPreview(msg) {
  if (!isCurrentTocMessage(msg, 'preview')) return;
  state.tocPreviewPending = false;
  const result = msg.result && typeof msg.result === 'object' ? msg.result : null;
  state.tocPreview = result;
  if (result) {
    setTocStatus(`预览 · ${tocGenerationSummary(result)}${formatTocWarnings(result.warnings)}`);
  } else {
    setTocStatus('没有预览结果。', true);
  }
  updateTxtTocEditorUi();
  if (state.tocOpen) renderTocList();
}

function onTocPreviewFailed(msg) {
  if (!isCurrentTocMessage(msg, 'preview')) return;
  state.tocPreviewPending = false;
  state.tocPreview = null;
  const error = msg.error || {};
  setTocStatus(error.message || '预览目录失败。', true);
  updateTxtTocEditorUi();
  if (state.tocOpen) renderTocList();
}

async function onTocApplied(msg) {
  if (!isCurrentTocMessage(msg, 'apply')) return;
  state.tocApplyPending = false;
  const result = msg.result && typeof msg.result === 'object' ? msg.result : null;
  const generation = result && result.generation && typeof result.generation === 'object' ? result.generation : null;
  if (!generation) {
    setTocStatus('应用目录失败：没有返回目录结果。', true);
    updateTxtTocEditorUi();
    return;
  }
  state.toc = normalizeToc(generation.toc);
  state.sectionCount = Number.isFinite(Number(generation.section_count))
    ? Math.max(0, Number(generation.section_count))
    : state.sectionCount;
  state.tocRules = normalizeTocRules(result.rules);
  state.tocPreview = null;
  setTocStatus(`已应用 · ${tocGenerationSummary(generation)}`);
  updateTocToggleVisibility();
  updateTxtTocEditorUi();
  if (state.tocOpen) {
    state.tocQuery = '';
    if (tocFilter) tocFilter.value = '';
    renderTocList();
    syncTocActive(false);
  }
  const anchor = result.anchor_section;
  if (anchor != null && Number.isFinite(Number(anchor))) {
    loadSection(Number(anchor), { kind: 'start' });
  }
  notify('已更新目录');
}

function onTocApplyFailed(msg) {
  if (!isCurrentTocMessage(msg, 'apply')) return;
  state.tocApplyPending = false;
  const error = msg.error || {};
  setTocStatus(error.message || '应用目录失败。', true);
  updateTxtTocEditorUi();
}

const SAVE_PRESETS = {
  minimal: {
    inline: false, legacy: false, embedded: false, css: false,
    alt: false, math: false, remoteLinks: false, ncx: true,
  },
  standard: {
    inline: true, legacy: true, embedded: true, css: true,
    alt: true, math: true, remoteLinks: false, ncx: false,
  },
  strict: {
    inline: true, legacy: true, embedded: true, css: true,
    alt: true, math: true, remoteLinks: true, ncx: false,
  },
};

function isSaveOptionsOpen() {
  return !!(saveOptions && !saveOptions.classList.contains('hidden'));
}

function setSaveOptionControls(options) {
  if (saveOptInline) saveOptInline.checked = !!options.inline;
  if (saveOptLegacy) saveOptLegacy.checked = !!options.legacy;
  if (saveOptEmbedded) saveOptEmbedded.checked = !!options.embedded;
  if (saveOptCss) saveOptCss.checked = !!options.css;
  if (saveOptAlt) saveOptAlt.checked = !!options.alt;
  if (saveOptMath) saveOptMath.checked = !!options.math;
  if (saveOptRemoteLinks) saveOptRemoteLinks.checked = !!options.remoteLinks;
  if (saveOptNcx) saveOptNcx.checked = !!options.ncx;
}

function syncSaveOptionsFromPreset() {
  if (!saveOptionsPreset) return;
  const preset = SAVE_PRESETS[saveOptionsPreset.value] || SAVE_PRESETS.standard;
  setSaveOptionControls(preset);
}

function openSaveOptions() {
  if (!saveOptions) return;
  if (saveOptionsPreset) {
    saveOptionsPreset.value = 'standard';
    syncSaveOptionsFromPreset();
  }
  saveOptions.classList.remove('hidden');
  if (saveOptionsPreset) saveOptionsPreset.focus();
}

function closeSaveOptions() {
  if (!saveOptions) return;
  saveOptions.classList.add('hidden');
  if (saveEpub3Btn && state.bookId != null) saveEpub3Btn.focus();
}

function readSaveOptions() {
  return {
    strip_inline_styles: !!(saveOptInline && saveOptInline.checked),
    strip_legacy_markup: !!(saveOptLegacy && saveOptLegacy.checked),
    strip_embedded_media: !!(saveOptEmbedded && saveOptEmbedded.checked),
    sanitize_css: !!(saveOptCss && saveOptCss.checked),
    fill_missing_alt: !!(saveOptAlt && saveOptAlt.checked),
    convert_legacy_math: !!(saveOptMath && saveOptMath.checked),
    strip_remote_links: !!(saveOptRemoteLinks && saveOptRemoteLinks.checked),
    include_ncx: !!(saveOptNcx && saveOptNcx.checked),
  };
}

function requestSaveEpub3() {
  if (state.bookId == null || state.saveEpub3Pending) return;
  if (!supportsEpub3Save()) return;
  openSaveOptions();
}

function confirmSaveEpub3() {
  if (state.bookId == null || state.saveEpub3Pending) return;
  if (!supportsEpub3Save()) return;
  const options = readSaveOptions();
  closeSaveOptions();
  state.saveEpub3Pending = true;
  state.requestSeq += 1;
  state.saveEpub3RequestId = state.requestSeq;
  updateSaveEpub3Visibility();
  send({
    type: 'save_epub3_as',
    request_id: state.saveEpub3RequestId,
    generation: state.generation,
    book_id: state.bookId,
    options,
  });
}

function isCurrentSaveMessage(msg) {
  if (msg.generation != null && msg.generation !== state.generation) return false;
  if (msg.book_id != null && state.bookId != null && msg.book_id !== state.bookId) return false;
  if (state.saveEpub3Pending && msg.request_id != null && msg.request_id !== state.saveEpub3RequestId) return false;
  return true;
}

function showSaveFeedback(text) {
  if (overlay && !overlay.classList.contains('hidden')) {
    showHomeToast(text);
  } else {
    notify(text);
  }
}

function isCheckReportOpen() {
  return !!(checkReport && !checkReport.classList.contains('hidden'));
}

function closeCheckReport() {
  if (checkReport) checkReport.classList.add('hidden');
}

function showCheckReportError(error) {
  if (!checkReport || !checkReportBody) return;
  checkReportTitle.textContent = 'EPUB 检查';
  checkReportBody.textContent = '';
  checkReportBody.scrollTop = 0;
  const p = document.createElement('p');
  p.className = 'check-report-summary';
  p.textContent = (error && error.message) ? error.message : '检查失败。';
  checkReportBody.appendChild(p);
  if (error && error.hint) {
    const hint = document.createElement('p');
    hint.className = 'check-item-hint';
    hint.textContent = error.hint;
    checkReportBody.appendChild(hint);
  }
  checkReport.classList.remove('hidden');
}

function showCheckReport(report) {
  if (!checkReport || !checkReportBody || !report) return;
  const gradeLabels = { pass: '通过', notice: '提示', limited: '受限', unreadable: '不可读' };
  const severityLabels = { pass: '通过', notice: '提示', limited: '受限', unreadable: '不可读' };
  checkReportTitle.textContent = `EPUB 检查报告 · ${report.file || ''}`;
  checkReportBody.textContent = '';
  checkReportBody.scrollTop = 0;

  const summary = document.createElement('p');
  summary.className = 'check-report-summary';
  const grade = document.createElement('strong');
  grade.textContent = gradeLabels[report.grade] || report.grade || '未知';
  summary.appendChild(grade);
  summary.appendChild(document.createTextNode(` — ${report.summary || ''}`));
  if (report.stats && Number.isFinite(report.stats.sampled_pages) && Number.isFinite(report.stats.pages)) {
    summary.appendChild(document.createTextNode(`（抽样 ${report.stats.sampled_pages}/${report.stats.pages} 节）`));
  }
  checkReportBody.appendChild(summary);

  const checks = Array.isArray(report.checks) ? report.checks : [];
  const groups = [
    { title: 'EPUB3 规范与清洗', items: [] },
    { title: '文字解析', items: [] },
    { title: '图片解析', items: [] },
    { title: '其他检查', items: [] },
  ];
  for (const check of checks) {
    if (!check) continue;
    const id = String(check.id || '');
    if (id === 'epub3_compliance' || id === 'epub_cleanup' || id === 'epub_package' || id === 'epub_legacy_math') groups[0].items.push(check);
    else if (id === 'epub_sections' || id === 'epub_text') groups[1].items.push(check);
    else if (id === 'epub_images') groups[2].items.push(check);
    else groups[3].items.push(check);
  }
  for (const group of groups) {
    if (group.items.length === 0) continue;
    const section = document.createElement('section');
    section.className = 'check-group';
    const h = document.createElement('h3');
    h.className = 'check-group-title';
    h.textContent = group.title;
    section.appendChild(h);
    for (const check of group.items) {
      const item = document.createElement('div');
      item.className = 'check-item';
      const row = document.createElement('div');
      row.className = 'check-item-row';
      const title = document.createElement('span');
      title.className = 'check-item-title';
      title.textContent = check.title || check.id || '';
      const badge = document.createElement('span');
      badge.className = `check-badge ${String(check.severity || '')}`;
      badge.textContent = severityLabels[check.severity] || check.severity || '';
      row.appendChild(title);
      row.appendChild(badge);
      item.appendChild(row);
      if (check.message) {
        const msg = document.createElement('div');
        msg.className = 'check-item-msg';
        msg.textContent = check.message;
        item.appendChild(msg);
      }
      if (check.hint) {
        const hint = document.createElement('div');
        hint.className = 'check-item-hint';
        hint.textContent = check.hint;
        item.appendChild(hint);
      }
      section.appendChild(item);
    }
    checkReportBody.appendChild(section);
  }
  checkReport.classList.remove('hidden');
}

function onSaveEpub3Done(msg) {
  if (!isCurrentSaveMessage(msg)) return;
  state.saveEpub3Pending = false;
  updateSaveEpub3Visibility();
  const path = String(msg.path || '');
  const name = path.split(/[\\/]/).pop() || 'EPUB3 文件';
  showSaveFeedback(`已另存为 EPUB3：${name}`);
}

function onSaveEpub3Failed(msg) {
  if (!isCurrentSaveMessage(msg)) return;
  state.saveEpub3Pending = false;
  updateSaveEpub3Visibility();
  const error = msg.error || {};
  showSaveFeedback(error.message || '另存为失败');
}

function onSaveEpub3Cancelled(msg) {
  if (!isCurrentSaveMessage(msg)) return;
  state.saveEpub3Pending = false;
  updateSaveEpub3Visibility();
}

function requestPrint() {
  if (state.bookId == null) {
    showSaveFeedback('请先打开一本图书。');
    return;
  }
  if (state.printPending) return;
  if (!state.currentSectionReady || state.loadingSection) {
    notify('章节正在加载，请稍候再打印');
    return;
  }
  state.printPending = true;
  state.requestSeq += 1;
  const requestId = state.requestSeq;
  state.printRequestId = requestId;
  const generation = state.generation;
  const bookId = state.bookId;
  updatePrintVisibility();
  notify('正在准备打印…');
  preparePrintImages(generation, bookId).then(() => {
    if (!state.printPending || state.printRequestId !== requestId) return;
    if (generation !== state.generation || bookId !== state.bookId) {
      state.printPending = false;
      state.printRequestId = 0;
      updatePrintVisibility();
      return;
    }
    send({
      type: 'print_book',
      request_id: requestId,
      generation,
      book_id: bookId,
    });
  }).catch((err) => {
    if (!state.printPending || state.printRequestId !== requestId) return;
    state.printPending = false;
    state.printRequestId = 0;
    updatePrintVisibility();
    showSaveFeedback('打印准备失败。');
    send({ type: 'debug_log', message: `print prepare failed: ${String(err && err.stack ? err.stack : err)}` });
  });
}

function isCurrentPrintMessage(msg) {
  if (msg.generation != null && msg.generation !== state.generation) return false;
  if (msg.book_id != null && state.bookId != null && msg.book_id !== state.bookId) return false;
  if (state.printPending && msg.request_id != null && msg.request_id !== state.printRequestId) return false;
  return true;
}

function onPrintDone(msg) {
  if (!isCurrentPrintMessage(msg)) return;
  const wasPending = state.printPending;
  state.printPending = false;
  state.printRequestId = 0;
  updatePrintVisibility();
  if (wasPending) {
    notify('已打开打印面板');
  }
}

function onPrintFailed(msg) {
  if (!isCurrentPrintMessage(msg)) return;
  state.printPending = false;
  state.printRequestId = 0;
  updatePrintVisibility();
  const error = msg.error || {};
  showSaveFeedback(error.message || '打印失败');
}

function activeTocIndex() {
  if (!state.toc.length || state.section == null) return -1;

  const sectionIndices = [];
  for (let i = 0; i < state.toc.length; i++) {
    if (state.toc[i].section === state.section) sectionIndices.push(i);
  }

  if (sectionIndices.length > 0) {
    // Exact fragment match wins.
    if (state.currentFragment) {
      const exact = sectionIndices.find((i) => state.toc[i].fragment === state.currentFragment);
      if (exact !== undefined) return exact;

      // If current visible fragment is not itself a TOC entry, pick the last TOC
      // fragment entry that appears at or before currentFragment in DOM order.
      const fragIds = new Map();
      sectionIndices.forEach((i) => {
        const frag = state.toc[i].fragment;
        if (frag) fragIds.set(frag, i);
      });
      if (fragIds.size > 0 && state.flowEl) {
        const candidates = state.flowEl.querySelectorAll('[id]');
        let lastSeenToc = -1;
        let matchedCurrent = false;
        for (const el of candidates) {
          const id = el.id;
          if (!id) continue;
          if (fragIds.has(id)) lastSeenToc = fragIds.get(id);
          if (id === state.currentFragment) {
            matchedCurrent = true;
            break;
          }
        }
        if (matchedCurrent && lastSeenToc >= 0) return lastSeenToc;
      }
    }

    // No fragment context: prefer section-level entry, else first entry in section.
    const noFrag = sectionIndices.find((i) => !state.toc[i].fragment);
    return noFrag !== undefined ? noFrag : sectionIndices[0];
  }

  // Current section has no direct TOC entry: nearest preceding section entry.
  let chosen = -1;
  for (let i = 0; i < state.toc.length; i++) {
    if (state.toc[i].section <= state.section) chosen = i;
  }
  return chosen;
}

function tocDisplayItems() {
  if (isTxtFormat() && state.tocPreview && Array.isArray(state.tocPreview.toc)) {
    return normalizeToc(state.tocPreview.toc);
  }
  return state.toc;
}

function filteredTocEntries() {
  const q = (state.tocQuery || '').trim().toLocaleLowerCase();
  const entries = tocDisplayItems().map((item, index) => ({ item, index }));
  if (!q) return entries;
  return entries.filter(({ item }) => (item.title || '').toLocaleLowerCase().includes(q));
}

function renderTocList() {
  if (!tocList) return;
  tocList.replaceChildren();
  const items = tocDisplayItems();
  const previewMode = isTxtFormat() && Boolean(state.tocPreview && Array.isArray(state.tocPreview.toc));
  if (!items.length) {
    const li = document.createElement('li');
    li.className = 'toc-empty';
    li.textContent = isTxtFormat() ? '尚未识别到目录，可调整规则后预览或应用' : '本书没有可用目录';
    tocList.appendChild(li);
    return;
  }
  const entries = filteredTocEntries();
  if (!entries.length) {
    const li = document.createElement('li');
    li.className = 'toc-empty';
    li.textContent = '没有匹配的目录项';
    tocList.appendChild(li);
    return;
  }
  const active = previewMode ? -1 : activeTocIndex();
  for (const { item, index } of entries) {
    const li = document.createElement('li');
    li.className = 'toc-item' + (index === active ? ' active' : '') + (previewMode ? ' preview' : '');
    const btn = document.createElement('button');
    btn.type = 'button';
    btn.dataset.tocIndex = String(index);
    if (previewMode) {
      btn.disabled = true;
      btn.setAttribute('aria-disabled', 'true');
    }
    btn.style.paddingLeft = `${16 + item.depth * 14}px`;
    btn.setAttribute('aria-current', index === active ? 'true' : 'false');
    const label = document.createElement('span');
    label.className = 'toc-label';
    label.textContent = item.title;
    btn.appendChild(label);
    li.appendChild(btn);
    tocList.appendChild(li);
  }
}

function syncTocActive(scrollIntoView = false) {
  if (isTxtFormat() && state.tocPreview) return;
  if (!tocList || !state.toc.length) return;
  const active = activeTocIndex();
  const items = Array.from(tocList.querySelectorAll('.toc-item'));
  items.forEach((el) => {
    const btn = el.querySelector('button[data-toc-index]');
    const idx = btn ? Number(btn.dataset.tocIndex) : -1;
    const on = idx === active;
    el.classList.toggle('active', on);
    if (btn) btn.setAttribute('aria-current', on ? 'true' : 'false');
  });
  if (scrollIntoView && active >= 0) {
    const activeEl = items.find((el) => {
      const btn = el.querySelector('button[data-toc-index]');
      return btn && Number(btn.dataset.tocIndex) === active;
    });
    if (activeEl) activeEl.scrollIntoView({ block: 'nearest' });
  }
}

function openToc() {
  if (!state.bookId || !tocPanel) return;
  if (state.settingsOpen) closeSettings();
  state.tocOpen = true;
  if (tocFilter) tocFilter.value = state.tocQuery || '';
  updateTxtTocEditorUi();
  renderTocList();
  tocPanel.classList.remove('hidden');
  updateTocToggleVisibility();
  syncTocActive(true);
  // Focus filter for quick narrowing when there are many entries; otherwise active item.
  const activeBtn = tocList ? tocList.querySelector('.toc-item.active button') : null;
  if (tocFilter && tocDisplayItems().length > 12) tocFilter.focus();
  else if (activeBtn) activeBtn.focus();
  else if (tocFilter) tocFilter.focus();
  else if (tocClose) tocClose.focus();
}

function closeToc({ restoreFocus = true } = {}) {
  if (!tocPanel) return;
  const wasOpen = state.tocOpen;
  state.tocOpen = false;
  tocPanel.classList.add('hidden');
  updateTocToggleVisibility();
  if (restoreFocus && wasOpen && tocToggle && tocToggle.classList.contains('visible')) tocToggle.focus();
}

function toggleToc() {
  if (state.tocOpen) closeToc();
  else openToc();
}

function jumpToTocIndex(index) {
  if (isTxtFormat() && state.tocPreview) return;
  const item = state.toc[index];
  if (!item || state.bookId == null) return;
  const target = item.fragment ? { kind: 'named', id: item.fragment } : { kind: 'start' };
  closeToc();
  if (state.section === item.section && state.currentSectionReady) {
    const located = locateAnchor(target);
    if (located != null) {
      pushLocationHistory();
      scrollToPage(located);
      state.currentFragment = item.fragment || visibleNamedAnchor();
      syncTocActive(false);
      notify(item.title);
      return;
    }
    // Same section but anchor not found (e.g. missing id): keep current page rather than reload.
    notify('未找到目录定位');
    return;
  }
  if (state.currentSectionReady) pushLocationHistory();
  notify(item.title);
  loadSection(item.section, target);
}

// ---------------------------------------------------------------------------
// Shadow root, theme
// ---------------------------------------------------------------------------

function ensureShadow() {
  if (state.shadow) return state.readerReady;
  const shadow = bookRoot.attachShadow({ mode: 'open' });
  shadow.innerHTML = [
    '<style id="pub-css"></style>',
    '<link id="reader-css" rel="stylesheet" href="/app/css/reader.css">',
    '<div class="ul-reader" data-theme="warm">',
    '  <div class="ul-sheet"><div class="ul-page"><div class="ul-flow" lang="und"></div></div></div>',
    '</div>',
    '<div class="ul-lightbox" hidden role="dialog" aria-modal="true" aria-label="图片查看">',
    '  <button type="button" class="ul-lightbox-close" aria-label="关闭图片查看">×</button>',
    '  <div class="ul-lightbox-stage"><img class="ul-lightbox-img" alt=""></div>',
    '  <div class="ul-lightbox-bar"><span class="ul-lightbox-caption"></span><button type="button" class="ul-lightbox-toggle">1:1 原始像素</button></div>',
    '</div>',
  ].join('');
  state.shadow = shadow;
  state.publisherStyle = shadow.querySelector('#pub-css');
  state.readerEl = shadow.querySelector('.ul-reader');
  state.sheetEl = shadow.querySelector('.ul-sheet');
  state.pageEl = shadow.querySelector('.ul-page');
  state.flowEl = shadow.querySelector('.ul-flow');
  applyTypographyOverrideClasses();
  state.lightboxEl = shadow.querySelector('.ul-lightbox');
  state.lightboxImg = shadow.querySelector('.ul-lightbox-img');
  state.lightboxStage = shadow.querySelector('.ul-lightbox-stage');
  state.lightboxCaption = shadow.querySelector('.ul-lightbox-caption');
  state.lightboxToggle = shadow.querySelector('.ul-lightbox-toggle');
  state.lightboxClose = shadow.querySelector('.ul-lightbox-close');
  if (state.lightboxClose) state.lightboxClose.addEventListener('click', closeLightbox);
  if (state.lightboxToggle) state.lightboxToggle.addEventListener('click', () => setLightboxActual(!state.lightboxActual));
  if (state.lightboxImg) state.lightboxImg.addEventListener('dblclick', () => setLightboxActual(!state.lightboxActual));
  if (state.lightboxEl) {
    state.lightboxEl.addEventListener('click', (event) => {
      if (event.target === state.lightboxEl || event.target === state.lightboxStage) closeLightbox();
    });
  }
  const link = shadow.querySelector('#reader-css');
  state.readerReady = new Promise((resolve) => {
    let done = false;
    const finish = () => {
      if (done) return;
      done = true;
      resolve();
    };
    if (link.sheet) finish();
    link.addEventListener('load', finish, { once: true });
    link.addEventListener('error', finish, { once: true });
    window.setTimeout(finish, 1500);
  });
  return state.readerReady;
}

function applyThemeStyle(theme) {
  if (!theme || !theme.colors || !theme.typography) return;
  state.theme = theme;
  const root = document.documentElement;
  const c = theme.colors;
  const t = theme.typography;
  root.style.setProperty('--reader-background', c.background);
  applyFocusSurface();
  root.style.setProperty('--reader-shadow', c.shadow || c.heading_primary);
  root.style.setProperty('--reader-heading-primary', c.heading_primary);
  root.style.setProperty('--reader-heading-secondary', c.heading_secondary);
  root.style.setProperty('--reader-text', c.text);
  root.style.setProperty('--reader-secondary', c.secondary);
  root.style.setProperty('--reader-rule', c.rule);
  root.style.setProperty('--reader-rule-strong', c.rule_strong);
  root.style.setProperty('--reader-selection', c.selection);
  const code = theme.code;
  if (code) {
    root.style.setProperty('--reader-code-background', code.background);
    root.style.setProperty('--reader-code-border', code.border);
    root.style.setProperty('--reader-code-text', code.text);
    root.style.setProperty('--reader-code-comment', code.comment);
    root.style.setProperty('--reader-code-keyword', code.keyword);
    root.style.setProperty('--reader-code-string', code.string);
    root.style.setProperty('--reader-code-number', code.number);
    root.style.setProperty('--reader-code-function', code.function);
    root.style.setProperty('--reader-code-tag', code.tag);
    root.style.setProperty('--reader-code-variable', code.variable);
  }
  root.dataset.theme = theme.id;
  root.style.setProperty('--font-serif', t.font_stacks.latin_cjk);
  root.style.setProperty('--font-hant', t.font_stacks.traditional);
  root.style.setProperty('--font-kai', t.font_stacks.quote);
  root.style.setProperty('--font-mono', t.font_stacks.mono);
  root.style.setProperty('--line-height', String(t.line_height));
  root.style.setProperty('--para-gap', `${t.paragraph_gap_em}em`);
  root.style.setProperty('--indent', `${t.paragraph_indent_em}em`);
  root.style.setProperty('--letter-spacing', `${t.letter_spacing_em || 0}em`);
  root.style.setProperty('--reader-media-plate', theme.media_plate || c.background);
  if (state.readerEl) state.readerEl.dataset.theme = theme.id;
  state.fontSize = t.font_size_px;
  // Re-apply effective (page-scaled) typography without changing pagination
  // for color-only theme changes.
  applyMetrics(computeMetrics());
}

function applyTypographyOverrideClasses() {
  const flow = state.flowEl;
  if (!flow) return;
  const o = (state.typographyPlan && state.typographyPlan.user_overrides) || {};
  flow.classList.toggle('ul-user-font', Boolean(o.font));
  flow.classList.toggle('ul-user-line-height', Boolean(o.line_height));
  flow.classList.toggle('ul-user-gap', Boolean(o.paragraph_gap));
  flow.classList.toggle('ul-user-indent', Boolean(o.paragraph_indent));
  flow.classList.toggle('ul-user-align', Boolean(o.text_align));
  flow.classList.toggle('ul-user-letter-spacing', Boolean(o.letter_spacing));
  applyColorMode();
}

const PUBLISHER_LAYER_ORDER = '@layer reader.print, reader.base, publisher, reader.user, reader.ui;\n';

function publisherStylesheet(css) {
  return `${PUBLISHER_LAYER_ORDER}${css || ''}`;
}

function applyColorMode() {
  const flow = state.flowEl;
  if (!flow) return;
  const mode = (state.settings && state.settings.color_mode) || 'publisher';
  flow.classList.toggle('ul-theme-colors', mode === 'theme');
}

/* Apply the Rust-resolved TypographyPlan. Precedence is expressed entirely by
   CSS custom properties and override classes; this function never branches on
   language. */
function applyTypographyPlan(plan) {
  if (!plan) return;
  state.typographyPlan = plan;
  const root = document.documentElement;
  const stacks = plan.font_stacks || {};
  if (stacks.latin_cjk) root.style.setProperty('--font-serif', stacks.latin_cjk);
  if (stacks.traditional) root.style.setProperty('--font-hant', stacks.traditional);
  if (stacks.quote) root.style.setProperty('--font-kai', stacks.quote);
  if (stacks.mono) root.style.setProperty('--font-mono', stacks.mono);
  root.style.setProperty('--line-height', String(plan.line_height));
  root.style.setProperty('--para-gap', `${plan.paragraph_gap_em}em`);
  root.style.setProperty('--indent', `${plan.paragraph_indent_em}em`);
  root.style.setProperty('--letter-spacing', `${plan.letter_spacing_em || 0}em`);
  root.style.setProperty('--body-align', plan.text_align || 'start');
  root.style.setProperty('--line-break', plan.line_break || 'auto');
  root.style.setProperty('--hyphens', plan.hyphens || 'manual');
  root.style.setProperty('--hanging-punctuation', plan.hanging_punctuation ? 'allow-end' : 'none');
  const size = Number(plan.font_size_px);
  if (Number.isFinite(size) && size > 0) state.fontSize = size;
  applyTypographyOverrideClasses();
  if (state.readerEl) applyMetrics(computeMetrics());
}

function typographyPlanChanged(a, b) {
  if (a === b) return false;
  if (!a || !b) return true;
  return JSON.stringify(a) !== JSON.stringify(b);
}

function parseFontFaceFamilies(cssText) {
  const out = [];
  if (!cssText) return out;
  const re = /@font-face\s*\{([^}]*)\}/gi;
  let m;
  while ((m = re.exec(cssText))) {
    const block = m[1] || '';
    const fm = block.match(/font-family\s*:\s*([^;]+);?/i);
    if (!fm) continue;
    let name = fm[1].trim();
    if ((name.startsWith('"') && name.endsWith('"')) || (name.startsWith("'") && name.endsWith("'"))) {
      name = name.slice(1, -1);
    }
    name = name.trim();
    if (name) out.push(name);
  }
  return Array.from(new Set(out));
}

async function ensurePublisherFontsLoaded(cssText) {
  if (!document.fonts) return;
  const families = parseFontFaceFamilies(cssText);
  const loads = [];
  for (const family of families) {
    const quoted = `"${family.replace(/"/g, '\"')}"`;
    loads.push(document.fonts.load(`1em ${quoted}`, '中文AaBb0123'));
    loads.push(document.fonts.load(`700 1em ${quoted}`, '中文AaBb0123'));
    loads.push(document.fonts.load(`italic 1em ${quoted}`, '中文AaBb0123'));
  }
  try {
    await Promise.race([
      Promise.all(loads.map((p) => p.catch(() => []))),
      new Promise((resolve) => window.setTimeout(resolve, 2500)),
    ]);
    if (document.fonts.ready) {
      await Promise.race([document.fonts.ready, new Promise((resolve) => window.setTimeout(resolve, 800))]);
    }
  } catch (_err) {
    /* fallback */
  }
}

async function ensureFontLoaded(settings) {
  const s = settings || state.settings;
  const family = s ? FONT_FAMILIES[s.font] : null;
  try {
    if (document.fonts && document.fonts.load) {
      const loads = [];
      if (family) loads.push(document.fonts.load(`20px "${family}"`, '中文阅读永'));
      // The bundled Latin serif is used by every serif stack (body, headings,
      // emphasis), so make sure regular/italic/bold are ready before measuring.
      const latinText = 'The quick brown fox 0123456789';
      for (const face of [
        '400 20px "Uly Latin Serif"',
        'italic 400 20px "Uly Latin Serif"',
        '700 20px "Uly Latin Serif"',
        'italic 700 20px "Uly Latin Serif"',
      ]) {
        loads.push(document.fonts.load(face, latinText));
      }
      await Promise.race([
        Promise.all(loads.map((p) => p.catch(() => []))),
        new Promise((resolve) => window.setTimeout(resolve, 2500)),
      ]);
    }
    if (document.fonts && document.fonts.ready) {
      await Promise.race([document.fonts.ready, new Promise((resolve) => window.setTimeout(resolve, 600))]);
    }
  } catch (_err) {
    /* fall back to system fonts */
  }
}

function settingsAffectLayout(a, b) {
  if (!a || !b) return false;
  return (
    a.font !== b.font ||
    a.font_size_px !== b.font_size_px ||
    a.line_height !== b.line_height ||
    a.paragraph_gap_em !== b.paragraph_gap_em ||
    a.letter_spacing_em !== b.letter_spacing_em ||
    a.paragraph_indent_em !== b.paragraph_indent_em ||
    a.text_align !== b.text_align ||
    JSON.stringify(a.typography_overrides || {}) !== JSON.stringify(b.typography_overrides || {})
  );
}

function pageSpecChanged(a, b) {
  if (a === b) return false;
  if (!a || !b) return true;
  return (
    a.format !== b.format ||
    a.aspect_ratio !== b.aspect_ratio ||
    a.viewport_padding_ratio !== b.viewport_padding_ratio ||
    a.viewport_padding_min_px !== b.viewport_padding_min_px ||
    a.page_padding_x_ratio !== b.page_padding_x_ratio ||
    a.page_padding_y_ratio !== b.page_padding_y_ratio ||
    a.reference_width_px !== b.reference_width_px ||
    a.min_type_scale !== b.min_type_scale ||
    a.max_type_scale !== b.max_type_scale ||
    a.min_font_px !== b.min_font_px ||
    a.column_gap_em !== b.column_gap_em
  );
}

function shouldRelayout(prevTheme, nextTheme) {
  if (!prevTheme || !nextTheme) return false;
  const a = prevTheme.typography;
  const b = nextTheme.typography;
  return (
    a.font_size_px !== b.font_size_px ||
    a.line_height !== b.line_height ||
    a.paragraph_gap_em !== b.paragraph_gap_em ||
    a.letter_spacing_em !== b.letter_spacing_em ||
    a.font_stacks.latin_cjk !== b.font_stacks.latin_cjk ||
    a.font_stacks.traditional !== b.font_stacks.traditional ||
    pageSpecChanged(prevTheme.page, nextTheme.page)
  );
}

function populateFontSelect() {
  if (!fontSelect) return;
  const current = fontSelect.value;
  fontSelect.replaceChildren();
  for (const font of state.fonts) {
    const opt = document.createElement('option');
    opt.value = font.id;
    opt.textContent = font.label;
    fontSelect.appendChild(opt);
  }
  if (current) fontSelect.value = current;
}

function renderSwatches() {
  if (!bgContainer) return;
  bgContainer.replaceChildren();
  for (const bg of state.backgrounds) {
    const btn = document.createElement('button');
    btn.type = 'button';
    btn.className = 'swatch';
    btn.dataset.bg = bg.id;
    btn.setAttribute('aria-label', bg.label);
    btn.title = bg.label;
    const chip = document.createElement('span');
    chip.className = 'swatch-chip';
    chip.style.background = bg.background;
    chip.style.color = bg.heading_primary;
    chip.textContent = '文';
    const name = document.createElement('span');
    name.className = 'swatch-name';
    name.textContent = bg.label;
    btn.append(chip, name);
    btn.addEventListener('click', () => queueSettings({ background: bg.id }));
    bgContainer.appendChild(btn);
  }
}

function syncSettingsControls() {
  const s = state.settings;
  if (!s) return;
  const o = s.typography_overrides || DEFAULT_OVERRIDES;
  const plan = state.typographyPlan;
  const line = (o.line_height || !plan) ? s.line_height : plan.line_height;
  const gap = (o.paragraph_gap || !plan) ? s.paragraph_gap_em : plan.paragraph_gap_em;
  const track = (o.letter_spacing || !plan) ? s.letter_spacing_em : plan.letter_spacing_em;
  if (fontSelect) fontSelect.value = s.font;
  if (colorModeSelect) colorModeSelect.value = s.color_mode || 'publisher';
  if (sizeInput) sizeInput.value = String(s.font_size_px);
  if (lineInput) lineInput.value = String(line);
  if (gapInput) gapInput.value = String(gap);
  if (trackInput) trackInput.value = String(track);
  if (outSize) outSize.textContent = `${Math.round(s.font_size_px)} px`;
  if (outLine) outLine.textContent = `${Number(line).toFixed(2)}`;
  if (outGap) outGap.textContent = `${Number(gap).toFixed(2)} em`;
  if (outTrack) outTrack.textContent = `${Number(track).toFixed(2)} em`;
  if (bgContainer) {
    for (const btn of bgContainer.querySelectorAll('.swatch')) {
      const selected = btn.dataset.bg === s.background;
      btn.classList.toggle('selected', selected);
      btn.setAttribute('aria-pressed', selected ? 'true' : 'false');
    }
  }
}

function onSettingsSnapshot(msg) {
  state.settings = mergeSettings(msg.settings);
  state.fonts = Array.isArray(msg.fonts) ? msg.fonts : [];
  state.backgrounds = Array.isArray(msg.backgrounds) ? msg.backgrounds : [];
  populateFontSelect();
  renderSwatches();
  if (msg.theme) applyThemeStyle(msg.theme);
  if (msg.typography_plan) applyTypographyPlan(msg.typography_plan);
  applyColorMode();
  syncSettingsControls();
}

function queueSettings(patch) {
  if (!state.settings) state.settings = mergeSettings({});
  const prev = state.settings;
  const p = patch || {};
  const hasOverridePatch = Object.prototype.hasOwnProperty.call(p, 'typography_overrides');
  const nextOverrides = {
    ...DEFAULT_OVERRIDES,
    ...(prev.typography_overrides || {}),
    ...(hasOverridePatch ? (p.typography_overrides || {}) : {}),
  };
  if (!hasOverridePatch) {
    if (Object.prototype.hasOwnProperty.call(p, 'font')) nextOverrides.font = true;
    if (Object.prototype.hasOwnProperty.call(p, 'line_height')) nextOverrides.line_height = true;
    if (Object.prototype.hasOwnProperty.call(p, 'paragraph_gap_em')) nextOverrides.paragraph_gap = true;
    if (Object.prototype.hasOwnProperty.call(p, 'letter_spacing_em')) nextOverrides.letter_spacing = true;
    if (Object.prototype.hasOwnProperty.call(p, 'paragraph_indent_em')) {
      nextOverrides.paragraph_indent = p.paragraph_indent_em != null;
    }
    if (Object.prototype.hasOwnProperty.call(p, 'text_align')) {
      nextOverrides.text_align = p.text_align != null;
    }
  }
  const next = mergeSettings({ ...prev, ...p, typography_overrides: nextOverrides });
  const affects = settingsAffectLayout(prev, next);
  state.settings = next;
  applyColorMode();
  syncSettingsControls();
  if (affects && !state.layoutChangePending) {
    state.pendingLayoutAnchor = state.currentSectionReady
      ? (captureAnchor(state.page) || { kind: 'start' })
      : { kind: 'start' };
    state.layoutChangePending = true;
  }
  window.clearTimeout(state.settingsDebounce);
  state.settingsDebounce = window.setTimeout(() => {
    if (!state.settings) return;
    send({ type: 'update_settings', generation: state.generation, settings: state.settings });
  }, 45);
}

async function onThemeChanged(msg) {
  const prevTheme = state.theme;
  const prevPlan = state.typographyPlan;
  const wasLayoutPending = state.layoutChangePending;
  if (msg.settings) state.settings = mergeSettings(msg.settings);
  if (Array.isArray(msg.fonts) && msg.fonts.length) {
    state.fonts = msg.fonts;
    populateFontSelect();
  }
  if (Array.isArray(msg.backgrounds) && msg.backgrounds.length) {
    state.backgrounds = msg.backgrounds;
    renderSwatches();
  }
  applyThemeStyle(msg.theme);
  applyTypographyPlan(msg.typography_plan || state.typographyPlan);
  applyColorMode();
  syncSettingsControls();
  const textChanged = shouldRelayout(prevTheme, msg.theme) || typographyPlanChanged(prevPlan, state.typographyPlan);
  if (textChanged || wasLayoutPending) {
    await ensureFontLoaded(state.settings);
    if (state.currentSectionReady) {
      relayoutWithAnchor(state.pendingLayoutAnchor || { kind: 'start' });
    } else {
      updateIndicator();
    }
    window.clearTimeout(state.layoutSettleTimer);
    state.layoutSettleTimer = window.setTimeout(() => {
      state.layoutChangePending = false;
      state.pendingLayoutAnchor = null;
    }, 320);
  } else {
    updateIndicator();
  }
}

function openSettings() {
  closeLightbox();
  if (!state.settings) state.settings = { ...DEFAULT_SETTINGS };
  syncSettingsControls();
  settingsEl.classList.remove('hidden');
  state.settingsOpen = true;
  window.setTimeout(() => {
    if (settingsClose) settingsClose.focus();
  }, 0);
}

function closeSettings() {
  settingsEl.classList.add('hidden');
  state.settingsOpen = false;
  if (document.activeElement && document.activeElement.blur) document.activeElement.blur();
}

function stepFontSize(delta) {
  const cur = state.settings ? state.settings.font_size_px : 20;
  const next = Math.max(15, Math.min(32, Math.round(cur + delta)));
  if (next !== cur) queueSettings({ font_size_px: next });
}

function resetFontSizeKey() {
  if (state.settings && state.settings.font_size_px !== 20) queueSettings({ font_size_px: 20 });
}

// ---------------------------------------------------------------------------
// Flow preparation and geometry
// ---------------------------------------------------------------------------

function isHeading(el) {
  return el.matches && el.matches('h1,h2,h3,h4,h5,h6');
}

function isByline(el) {
  return el.classList && el.classList.contains('byline');
}

function isKeepNextBlock(el) {
  return el.matches && el.matches('p,ul,ol,blockquote,pre,figure,table,div');
}

/* Wrap Latin/digit runs in .ul-latin so CJK letter-spacing does not loosen
   Western words and numerals (clreq: tracking is for Han, not inside Western
   runs). Text content and order are preserved, so anchor offsets are unchanged. */
function wrapLatinRuns(flow) {
  if (!flow || !flow.ownerDocument) return;
  const doc = flow.ownerDocument;
  const walker = doc.createTreeWalker(flow, NodeFilter.SHOW_TEXT, {
    acceptNode(node) {
      if (!node.nodeValue || !node.nodeValue.trim()) return NodeFilter.FILTER_REJECT;
      let el = node.parentElement;
      while (el && el !== flow) {
        if (el.namespaceURI && el.namespaceURI !== 'http://www.w3.org/1999/xhtml') {
          return NodeFilter.FILTER_REJECT;
        }
        if (LATIN_SKIP_TAGS.has(el.tagName)) return NodeFilter.FILTER_REJECT;
        el = el.parentElement;
      }
      return NodeFilter.FILTER_ACCEPT;
    },
  });
  const nodes = [];
  while (walker.nextNode()) nodes.push(walker.currentNode);
  for (const node of nodes) {
    const segments = [];
    let current = '';
    let currentCjk = null;
    for (const ch of Array.from(node.nodeValue)) {
      const cjk = CJK_TEXT_RE.test(ch);
      if (currentCjk === null || cjk === currentCjk) {
        current += ch;
        currentCjk = cjk;
      } else {
        segments.push({ text: current, cjk: currentCjk });
        current = ch;
        currentCjk = cjk;
      }
    }
    if (current) segments.push({ text: current, cjk: currentCjk });
    if (!segments.some((seg) => !seg.cjk && LATIN_ALNUM_RE.test(seg.text))) continue;
    const frag = doc.createDocumentFragment();
    for (const seg of segments) {
      if (!seg.cjk && LATIN_ALNUM_RE.test(seg.text)) {
        const span = doc.createElement('span');
        span.className = LATIN_SPAN_CLASS;
        span.textContent = seg.text;
        frag.appendChild(span);
      } else {
        frag.appendChild(doc.createTextNode(seg.text));
      }
    }
    node.parentNode.replaceChild(frag, node);
  }
}

/* Wrap heading runs + first following block in .ul-keep (break-inside: avoid). */
function wrapHeadingKeeps(flow) {
  const children = Array.from(flow.children);
  let i = 0;
  while (i < children.length) {
    const el = children[i];
    if (!isHeading(el)) {
      i += 1;
      continue;
    }
    const run = [];
    while (i < children.length && (isHeading(children[i]) || isByline(children[i]))) {
      run.push(children[i]);
      i += 1;
    }
    if (i < children.length && children[i].classList && !children[i].classList.contains('ul-keep') && isKeepNextBlock(children[i])) {
      run.push(children[i]);
      i += 1;
    }
    const wrapper = document.createElement('div');
    wrapper.className = 'ul-keep';
    flow.insertBefore(wrapper, run[0]);
    for (const node of run) wrapper.appendChild(node);
  }
}

/* Scale down MathML expressions that are wider than the text column so wide
   publisher equations never get clipped by the paginated page viewport. */
function fitMath(flow) {
  if (!flow) return;
  const maths = flow.querySelectorAll('math');
  if (!maths.length) return;
  const colW = Math.max(1, state.contentWidth || flow.clientWidth || flow.offsetWidth || 1);
  const colH = Math.max(1, (state.contentHeight || flow.clientHeight || flow.offsetHeight || 1) - 4);
  const pageEl = state.pageEl;
  const step = state.step || 1;
  const baseDefault = state.effectiveFontSize || state.fontSize || 20;

  const measure = (items) => {
    const pageRect = pageEl ? pageEl.getBoundingClientRect() : null;
    const scrollLeft = pageEl ? pageEl.scrollLeft : 0;
    const localLeftOf = (rect) => {
      if (!pageRect) return 0;
      const contentX = rect.left + scrollLeft - pageRect.left;
      const col = Math.floor((contentX + 0.5) / step);
      return contentX - col * step;
    };
    for (const item of items) {
      const rect = item.el.getBoundingClientRect();
      const leftOffset = Math.max(0, Math.ceil(localLeftOf(rect)));
      const availW = Math.max(1, colW - leftOffset);
      item.rect = rect;
      item.availW = availW;
      item.overW = rect.width > availW + 0.5;
      item.overH = rect.height > colH + 0.5;
    }
  };

  // Reset in one pass, then measure once.
  const items = [];
  for (const math of maths) {
    math.style.removeProperty('font-size');
    items.push({ el: math, base: baseDefault, factor: 1, done: false, rect: null, availW: colW, overW: false, overH: false });
  }
  // Read base font sizes after reset in a batch (getComputedStyle can force style recalc but not layout).
  for (const item of items) {
    const cs = getComputedStyle(item.el);
    item.base = parseFloat(cs.fontSize) || baseDefault;
  }
  measure(items);

  const active = [];
  for (const item of items) {
    if (!item.overW && !item.overH) continue;
    const rect = item.rect;
    let factor = Math.min(item.overW ? (item.availW - 1) / rect.width : 1, item.overH ? colH / rect.height : 1);
    factor = Math.max(0.25, factor);
    if (factor >= 0.999) continue;
    item.factor = factor;
    active.push(item);
  }
  if (!active.length) return;

  for (let pass = 0; pass < 4 && active.length; pass++) {
    // Write phase: batch style updates.
    for (const item of active) {
      item.el.style.fontSize = `${item.base * item.factor}px`;
    }
    // Read phase: batch measurements.
    measure(active);
    for (let i = active.length - 1; i >= 0; i--) {
      const item = active[i];
      if (!item.overW && !item.overH) {
        active.splice(i, 1);
        continue;
      }
      const rect = item.rect;
      const ratio = Math.min(item.overW && rect.width > 0 ? (item.availW - 1) / rect.width : 1, item.overH && rect.height > 0 ? colH / rect.height : 1);
      const nextFactor = Math.max(0.25, item.factor * Math.max(0.5, ratio));
      if (Math.abs(nextFactor - item.factor) < 0.002) {
        item.factor = nextFactor;
        item.el.style.fontSize = `${item.base * item.factor}px`;
        active.splice(i, 1);
        continue;
      }
      item.factor = nextFactor;
    }
  }
}
function detectPdfPageLayout() {
  if (!state.isPdf || !state.flowEl) return null;
  const img = state.flowEl.querySelector('.uly-pdf-page img[data-uly-res]');
  if (!img) return null;
  const nw = Number(img.getAttribute('data-uly-nw'));
  const nh = Number(img.getAttribute('data-uly-nh'));
  if (!(Number.isFinite(nw) && Number.isFinite(nh) && nw > 0 && nh > 0)) return null;
  // A PDF page is a fixed-layout paper page: the reader sheet takes the
  // original page's proportions and the rendered page bleeds to its edges.
  return { aspectRatio: nh / nw, fullBleed: true };
}

function computeMetrics() {
  const override = state.isPdf
    ? state.pdfPageLayout
    : (state.fixedPageLayout || null);
  return computePageMetrics(
    state.theme,
    state.fontSize,
    window.innerWidth,
    window.innerHeight,
    override,
    window.devicePixelRatio || 1,
    { edgeToEdge: state.focusMode },
  );
}

function applyFocusSurface() {
  const root = document.documentElement;
  if (state.focusMode) {
    root.style.setProperty('--reader-surface', FOCUS_SURROUND);
    return;
  }
  const colors = state.theme && state.theme.colors;
  if (colors) root.style.setProperty('--reader-surface', colors.surface || colors.background);
}

function applyFocusModeState(enabled) {
  const next = Boolean(enabled);
  const changed = state.focusMode !== next;
  state.focusMode = next;
  document.documentElement.classList.toggle('focus-mode', next);
  applyFocusSurface();
  if (changed && state.currentSectionReady) {
    const anchor = captureAnchor(state.page) || { kind: 'start' };
    relayoutWithAnchor(anchor);
  }
}

function enterFocusMode() {
  if (state.bookId == null || state.focusMode) return;
  send({ type: 'set_focus_mode', enabled: true });
}

function exitFocusMode() {
  if (!state.focusMode) return;
  send({ type: 'set_focus_mode', enabled: false });
}

function toggleFocusMode() {
  if (state.focusMode) exitFocusMode();
  else enterFocusMode();
}

/* Keep the transient page marker fully on one surface instead of straddling
   the sheet edge: center it inside the page's bottom paper margin when there
   is one, otherwise center it in the mat below a full-bleed page. */
function positionIndicatorForMetrics(m) {
  const gapBelowSheet = Math.max(0, m.viewportH - (m.y + m.pageH));
  let bottom;
  let onSheet = false;
  if (!m.fullBleed && m.padY >= INDICATOR_HEIGHT_PX + 4) {
    bottom = gapBelowSheet + (m.padY - INDICATOR_HEIGHT_PX) / 2;
  } else if (gapBelowSheet >= INDICATOR_HEIGHT_PX) {
    bottom = (gapBelowSheet - INDICATOR_HEIGHT_PX) / 2;
  } else {
    // Too little mat for the marker (small window): inset it on the sheet.
    bottom = gapBelowSheet + 6;
    onSheet = true;
  }
  document.documentElement.style.setProperty('--page-indicator-bottom', `${Math.max(0, Math.round(bottom))}px`);
  indicator.classList.toggle('on-sheet', onSheet);
}

function applyMetrics(m) {
  state.pageWidth = m.pageW;
  state.pageHeight = m.pageH;
  state.contentWidth = m.contentW;
  state.contentHeight = m.contentH;
  state.gap = m.gap;
  state.step = m.step;
  state.effectiveFontSize = m.fontSize;

  const root = document.documentElement;
  root.style.setProperty('--page-width', `${m.pageW}px`);
  root.style.setProperty('--page-height', `${m.pageH}px`);
  root.style.setProperty('--page-content-width', `${m.contentW}px`);
  root.style.setProperty('--page-content-height', `${m.contentH}px`);
  root.style.setProperty('--page-h', `${m.contentH}px`);
  root.style.setProperty('--page-scale', String(m.typeScale));
  root.style.setProperty('--font-size', `${m.fontSize}px`);

  const { sheetEl, pageEl, flowEl } = state;
  if (sheetEl) {
    sheetEl.style.left = `${m.x}px`;
    sheetEl.style.top = `${m.y}px`;
    sheetEl.style.width = `${m.pageW}px`;
    sheetEl.style.height = `${m.pageH}px`;
    if (state.theme && state.theme.page) {
      sheetEl.dataset.pageFormat = state.isPdf
        ? 'pdf'
        : (state.fixedPageLayout ? 'fixed' : (state.theme.page.format || 'a5'));
    }
  }
  positionIndicatorForMetrics(m);
  if (!pageEl || !flowEl) return;
  // .ul-page is the clipped multicol viewport inside the page's inner margins.
  pageEl.style.left = `${m.padX}px`;
  pageEl.style.top = `${m.padY}px`;
  pageEl.style.width = `${m.contentW}px`;
  pageEl.style.height = `${m.contentH}px`;
  // Keep the reflowable flow's width auto so publisher body/html margins and
  // padding (rewritten to .ul-flow) shrink the box inside the clipped page
  // viewport instead of pushing the right edge out of view.
  flowEl.style.width = 'auto';
  flowEl.style.height = `${m.contentH}px`;
  const fixed = state.fixedPageLayout;
  if (fixed && fixed.width > 0 && fixed.height > 0) {
    // Pre-paginated EPUB pages lay out in the publisher's viewport coordinate
    // space and are scaled as one canvas to the sheet. Absolute positioning,
    // nested SVG and page units therefore keep their exact relative geometry.
    const pageCount = Math.max(1, Number(fixed.pageCount) || 1);
    pageEl.style.columnWidth = 'auto';
    pageEl.style.columnCount = '1';
    pageEl.style.columnGap = '0px';
    flowEl.style.columnWidth = 'auto';
    flowEl.style.columnCount = '1';
    flowEl.style.width = `${fixed.width * pageCount}px`;
    flowEl.style.height = `${fixed.height}px`;
    flowEl.style.transformOrigin = 'top left';
    flowEl.style.transform = fixedPageTransform();
  } else {
    pageEl.style.columnWidth = `${m.contentW}px`;
    pageEl.style.columnCount = '';
    pageEl.style.columnGap = `${m.gap}px`;
    flowEl.style.columnWidth = '';
    flowEl.style.columnCount = '';
    flowEl.style.transformOrigin = '';
    flowEl.style.transform = '';
  }
}

/* Image layout: publisher intent, column/page fit, and device-pixel clarity
   are kept separate. CSS owns the visual box; the worker produces a bitmap at
   that box's device-pixel width. Unhinted illustrations fill the column up to
   a bounded upscale factor (2x the source's native size) rather than being
   capped to a tiny box on Retina screens. Vectors (SVG) are unrestricted.
   Legacy raster formulas are the exception: they stay at one source pixel per
   device pixel instead of being enlarged into a soft derivative. */
const INLINE_IMAGE_ANCESTOR_TAGS = new Set([
  'A', 'ABBR', 'B', 'BDI', 'BDO', 'BIG', 'CITE', 'CODE', 'DATA', 'DEL', 'DFN',
  'EM', 'FONT', 'I', 'INS', 'KBD', 'LABEL', 'MARK', 'Q', 'RB', 'RP', 'RT',
  'RTC', 'RUBY', 'S', 'SAMP', 'SMALL', 'SPAN', 'STRIKE', 'STRONG', 'SUB',
  'SUP', 'TIME', 'TT', 'U', 'VAR', 'WBR',
]);

function imageIsInlineInProse(img) {
  if (!img) return false;
  if (img.hasAttribute('data-uly-note-ref')) return true;
  const flow = state.flowEl;
  if (!flow) return false;
  if (img.closest('figure')) return false;
  let block = img.parentElement;
  while (block && block !== flow && INLINE_IMAGE_ANCESTOR_TAGS.has(block.tagName)) {
    block = block.parentElement;
  }
  if (!block || block === flow || block.tagName === 'FIGURE') return false;
  const walker = document.createTreeWalker(block, NodeFilter.SHOW_TEXT);
  let node;
  while ((node = walker.nextNode())) {
    if (isMeaningfulText(node.data)) return true;
  }
  for (const media of block.querySelectorAll('img, svg, video, canvas, object, embed, iframe')) {
    if (media !== img) return true;
  }
  return false;
}

/* Inline prose images (legacy formula GIFs, inline symbols, spacer pixels)
   must not become centered block illustrations. A standalone image in a
   paragraph/div/figure with no sibling text or media stays block-level. */
function markInlineImages() {
  const flow = state.flowEl;
  if (!flow) return;
  for (const img of flow.querySelectorAll('img[data-uly-res]')) {
    if (imageIsInlineInProse(img)) {
      img.setAttribute('data-uly-inline', '1');
    } else {
      img.removeAttribute('data-uly-inline');
    }
  }
}

function parseImageHintPx(raw, basis) {
  if (raw == null) return null;
  const s = String(raw).trim();
  if (!s) return null;
  if (s.endsWith('%')) {
    const pct = Number(s.slice(0, -1));
    return Number.isFinite(pct) && pct > 0 ? (basis * pct) / 100 : null;
  }
  const px = Number(s);
  return Number.isFinite(px) && px > 0 ? px : null;
}

function applyImageLayout() {
  const flow = state.flowEl;
  if (!flow) return;
  const dpr = Math.max(1, window.devicePixelRatio || 1);
  const colW = Math.max(1, state.contentWidth);
  const pageH = Math.max(1, state.contentHeight);
  const em = state.effectiveFontSize || state.fontSize || 20;
  const fixedLayout = Boolean(state.fixedPageLayout);
  const imgs = state.imageEls.length ? state.imageEls : flow.querySelectorAll('img[data-uly-res]');
  if (!imgs.length && !flow.querySelector('image[data-uly-res]')) return;
  const lineHeightCache = new WeakMap();
  const lineHeightOf = (el) => {
    if (!el) return em * 1.7;
    if (lineHeightCache.has(el)) return lineHeightCache.get(el);
    let lh = em * 1.7;
    try {
      const cs = getComputedStyle(el);
      const parsed = parseFloat(cs.lineHeight);
      if (Number.isFinite(parsed) && parsed > 0) {
        lh = parsed;
      } else {
        const fs = parseFloat(cs.fontSize);
        if (Number.isFinite(fs) && fs > 0) lh = fs * 1.7;
      }
    } catch (_) {}
    lineHeightCache.set(el, lh);
    return lh;
  };
  for (const img of imgs) {
    img.removeAttribute('data-uly-inline-icon');
    const nw = Number(img.getAttribute('data-uly-nw')) || 600;
    const nh = Number(img.getAttribute('data-uly-nh')) || 400;
    const ratio = nw / nh;
    const vector = img.getAttribute('data-uly-svg') === '1' || img.getAttribute('data-uly-media') === 'vector';
    if (img.hasAttribute('data-uly-note-ref')) {
      // Raster footnote glyphs are inline text-sized markers, not illustrations.
      // Skip block-image fitting; the inline width/height from hydration wins.
      img.style.removeProperty('--uly-w');
      img.style.removeProperty('--uly-h');
      const iconPx = Math.max(1, Math.round(em));
      img.dataset.ulyDisplayW = String(iconPx);
      img.dataset.ulyDisplayH = String(iconPx);
      img.dataset.ulyDisplayPx = String(Math.max(1, Math.round(iconPx * dpr)));
      continue;
    }
    if (fixedLayout) {
      // Fixed-layout pages keep publisher geometry untouched; only derive the
      // bitmap request width from the final scaled visual box.
      img.style.removeProperty('--uly-w');
      img.style.removeProperty('--uly-h');
      const r = img.getBoundingClientRect();
      const targetW = r.width > 0.5 ? r.width : colW;
      const targetH = r.height > 0.5 ? r.height : pageH;
      img.dataset.ulyDisplayW = String(Math.round(targetW));
      img.dataset.ulyDisplayH = String(Math.round(targetH));
      img.dataset.ulyDisplayPx = vector ? '0' : String(Math.max(1, Math.round(targetW * dpr)));
      continue;
    }
    const figure = img.closest('figure');
    let reserve = 2.6 * em;
    if (figure) {
      const caption = Array.from(figure.children).find((el) => el.tagName === 'FIGCAPTION');
      const captionH = caption ? (caption.offsetHeight || 0) : 0;
      // figure margins (1.55em + 1.35em) + caption top margin (0.7em)
      reserve = 3.7 * em + captionH;
    }
    const isVisuallyFixed = Boolean(img.closest('.uly-pdf-page'));
    const mediaKind = img.getAttribute('data-uly-media') || '';
    const mathImage = img.getAttribute('data-uly-math') === '1';
    // Bounded upscale: photos may grow to 2x their native CSS size on this
    // display; line art / transparent ink (when already classified) to 3x.
    // Legacy raster formulas (GIF/PNG math glyphs from TeX4ht/Calibre) are
    // rendered at their natural source CSS size (1 image px = 1 CSS px) so
    // their scale matches surrounding text/symbols. We request the source
    // bitmap at native resolution (no worker upscale) and let CSS
    // image-rendering keep edges crisp on HiDPI screens.
    const upscaleCap = mathImage
      ? 1.0
      : (mediaKind === 'lineart' || mediaKind === 'transparent') ? 3.0 : 2.0;
    const snapCss = (value) => Math.round(value * dpr) / dpr;
    let targetW;
    let targetH;
    if (isVisuallyFixed) {
      // A PDF page is the whole paper sheet.
      targetW = Math.max(1, colW);
      targetH = Math.max(1, pageH);
    } else {
      const maxH = Math.max(48, pageH - reserve);
      const aw = parseImageHintPx(img.getAttribute('data-uly-aw'), colW);
      const ah = parseImageHintPx(img.getAttribute('data-uly-ah'), pageH);
      const inlineProse = !mathImage && img.getAttribute('data-uly-inline') === '1';
      // Guide/lead glyphs embedded in prose are part of the text line, not
      // illustrations. Publisher hints (typically 4%) or small natural icons
      // should track the surrounding line height rather than fill the column.
      if (inlineProse) {
        const lineH = lineHeightOf(img.parentElement || flow);
        const smallHint = (aw != null && (aw <= lineH * 1.75 || aw <= colW * 0.15))
          || (ah != null && ah <= lineH * 1.75);
        const smallNatural = aw == null && ah == null
          && Math.max(nw, nh) <= Math.max(192, em * 12);
        if (smallHint || smallNatural) {
          targetH = Math.max(1, lineH);
          targetW = Math.max(1, targetH * ratio);
          if (targetW > colW) {
            targetW = colW;
            targetH = Math.max(1, targetW / ratio);
          }
          if (!vector) {
            const capW = (nw * upscaleCap) / dpr;
            if (targetW > capW) {
              targetW = capW;
              targetH = Math.max(1, targetW / ratio);
            }
          }
          targetW = Math.max(1, snapCss(targetW));
          targetH = Math.max(1, snapCss(targetH));
          img.setAttribute('data-uly-inline-icon', '1');
          img.style.setProperty('--uly-w', `${targetW}px`);
          img.style.setProperty('--uly-h', `${targetH}px`);
          img.dataset.ulyDisplayW = String(Math.round(targetW));
          img.dataset.ulyDisplayH = String(Math.round(targetH));
          img.dataset.ulyDisplayPx = vector ? '0' : String(Math.max(1, Math.round(targetW * dpr)));
          continue;
        }
      }
      // Keep illustrations well below half a page even when a wide publisher
      // hint and/or a large source bitmap would otherwise fill the column.
      // The opening section's lone image is usually the cover and may use the
      // full page budget; math images keep their formula-specific budget.
      const loneOpeningImage = state.section === 0 && imgs.length === 1
        && !mathImage && !inlineProse && !img.closest('figure');
      const illustrationMaxH = mathImage || loneOpeningImage
        ? maxH
        : Math.min(maxH, Math.max(48, pageH * 0.42));
      const fitH = mathImage ? maxH : illustrationMaxH;
      const fitW = Math.max(1, Math.min(colW, fitH * ratio));
      let hintW = aw != null ? aw : ah != null ? ah * ratio : null;
      // No publisher hint: treat as a block illustration and use the fit box.
      if (hintW == null) hintW = fitW;

      targetW = Math.min(hintW, fitW);
      if (!vector) {
        // Allow bounded upscaling instead of the old "never enlarge" cutoff,
        // which left small source images tiny on 2x screens.
        if (mathImage) {
          // Natural CSS size: 1 source pixel = 1 CSS pixel. Never shrink
          // below that just because the screen is HiDPI (that made formulas
          // unreadably small). Still cap to the column/fit box.
          targetW = Math.min(targetW, nw);
        } else {
          targetW = Math.min(targetW, (nw * upscaleCap) / dpr);
        }
      }
      targetW = Math.max(1, snapCss(targetW));
      targetH = Math.max(1, snapCss(targetW / ratio));
    }
    img.style.setProperty('--uly-w', `${targetW}px`);
    img.style.setProperty('--uly-h', `${targetH}px`);
    img.dataset.ulyDisplayW = String(Math.round(targetW));
    img.dataset.ulyDisplayH = String(Math.round(targetH));
    // Device-pixel width requested from the worker (0 = original bytes, e.g. SVG).
    // For math images request at most the source-native bitmap (never upscale
    // a low-res formula GIF/PNG into a blurry derivative). When the formula is
    // shrunk to fit the column, request the display-device width capped to source.
    if (vector) {
      img.dataset.ulyDisplayPx = '0';
    } else if (mathImage) {
      img.dataset.ulyDisplayPx = String(Math.max(1, Math.min(Math.round(nw), Math.round(targetW * dpr))));
    } else {
      img.dataset.ulyDisplayPx = String(Math.max(1, Math.round(targetW * dpr)));
    }
  }
  // Embedded raster/vector images inside preserved inline SVG (<image>).
  for (const el of flow.querySelectorAll('image[data-uly-res]')) {
    const nw = Number(el.getAttribute('data-uly-nw')) || 600;
    const nh = Number(el.getAttribute('data-uly-nh')) || 400;
    const ratio = nw / nh;
    const vector = el.getAttribute('data-uly-svg') === '1' || el.getAttribute('data-uly-media') === 'vector';
    const r = el.getBoundingClientRect();
    const targetW = r.width > 0.5 ? r.width : colW;
    const targetH = r.height > 0.5 ? r.height : Math.max(1, targetW / ratio);
    el.dataset.ulyDisplayW = String(Math.round(targetW));
    el.dataset.ulyDisplayH = String(Math.round(targetH));
    el.dataset.ulyDisplayPx = vector ? '0' : String(Math.max(1, Math.round(targetW * dpr)));
  }
}

function measurePages() {
  // PDF pages and pre-paginated EPUB pages are fixed sheets; fixed-layout
  // sections may contain several explicit page units split at pagebreak
  // markers, otherwise a single page.
  if (state.fixedPageLayout) {
    return Math.max(1, Number(state.fixedPageLayout.pageCount) || 1);
  }
  if (state.pdfPageLayout) return 1;
  const pageEl = state.pageEl;
  return Math.max(1, Math.round((pageEl.scrollWidth + state.gap) / state.step));
}

function isFixedMultiPage() {
  return Boolean(state.fixedPageLayout && state.fixedPageLayout.pageCount > 1);
}

const VISUAL_MEDIA_SELECTOR = 'img, svg, video, canvas, iframe, object, embed';

function isMeaningfulText(text) {
  return typeof text === 'string' && /[^\s\u200b\u200c\u200d\ufeff]/u.test(text);
}

/* Scan rendered content inside root. Every visible line of text and every
   media box reports its client rect(s) to markRect (if given). Returns true
   when at least one visible box exists. */
function scanVisualContent(root, markRect) {
  if (!root) return false;
  let found = false;
  const report = (rect) => {
    if (!rect || !(rect.width > 0.5) || !(rect.height > 0.5)) return;
    found = true;
    if (markRect) markRect(rect);
  };
  const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
  const range = document.createRange();
  let node;
  while ((node = walker.nextNode())) {
    if (!isMeaningfulText(node.data)) continue;
    const parent = node.parentElement;
    if (parent && parent.closest && parent.closest('script, style, noscript, template')) continue;
    if (parent && typeof parent.checkVisibility === 'function'
        && !parent.checkVisibility({ checkOpacity: false, checkVisibilityCSS: true, visibilityProperty: true })) continue;
    range.selectNodeContents(node);
    const rects = range.getClientRects();
    for (let i = 0; i < rects.length; i++) report(rects[i]);
  }
  for (const el of root.querySelectorAll(VISUAL_MEDIA_SELECTOR)) {
    if (!el.isConnected) continue;
    if (el.classList && el.classList.contains('ul-img-failed')) continue;
    const svgRoot = el.closest ? el.closest('svg') : null;
    if (svgRoot && el !== svgRoot) continue;
    if (typeof el.checkVisibility === 'function'
        && !el.checkVisibility({ checkOpacity: false, checkVisibilityCSS: true, visibilityProperty: true })) continue;
    report(el.getBoundingClientRect());
  }
  return found;
}

/* Which paginated columns/sheets contain visible content. Reflowable content
   is sliced into horizontal columns by WebKit's multicol engine; a blank
   column can appear at a forced break or as pagination overshoot. */
function computePageOccupancy(rawPages) {
  const count = Math.max(1, rawPages || 1);
  const occupied = new Array(count).fill(false);
  const flow = state.flowEl;
  if (!flow) return occupied;
  if (state.fixedPageLayout && isFixedMultiPage()) {
    let index = 0;
    for (const child of flow.children) {
      if (!child.classList || !child.classList.contains('ul-fixed-page-canvas')) continue;
      if (index < occupied.length) occupied[index] = scanVisualContent(child, null);
      index += 1;
    }
    return occupied;
  }
  if (state.fixedPageLayout || state.pdfPageLayout) {
    occupied[0] = scanVisualContent(flow, null);
    return occupied;
  }
  const pageEl = state.pageEl;
  if (!pageEl) return occupied;
  const vp = pageEl.getBoundingClientRect();
  const scrollLeft = pageEl.scrollLeft || 0;
  const step = state.step > 0 ? state.step : 1;
  const contentW = Math.max(1, state.contentWidth || step);
  scanVisualContent(flow, (rect) => {
    const x0 = rect.left - vp.left + scrollLeft;
    const x1 = x0 + rect.width;
    if (x1 <= 0.5) return;
    const first = Math.max(0, Math.floor(x0 / step));
    const last = Math.max(first, Math.floor((x1 - 0.5) / step));
    for (let col = first; col <= last; col++) {
      const colStart = col * step;
      if (x1 > colStart + 0.5 && x0 < colStart + contentW - 0.5) {
        while (occupied.length <= col) occupied.push(false);
        occupied[col] = true;
      }
    }
  });
  return occupied;
}

/* Recompute page count and occupancy for the current section. Trailing blank
   columns are dropped from the page count; returns false when the entire
   section has no visible content. */
function recomputePageLayout() {
  const rawPages = measurePages();
  const occupancy = computePageOccupancy(rawPages);
  let lastContent = -1;
  for (let i = occupancy.length - 1; i >= 0; i--) {
    if (occupancy[i]) {
      lastContent = i;
      break;
    }
  }
  if (lastContent < 0) {
    state.pages = 1;
    state.pageOccupancy = [false];
    return false;
  }
  const pages = Math.max(1, lastContent + 1);
  occupancy.length = pages;
  state.pages = pages;
  state.pageOccupancy = occupancy;
  return true;
}

function findContentPage(start, direction) {
  const occ = state.pageOccupancy || [];
  if (!occ.some(Boolean)) return -1;
  const total = Math.min(state.pages, occ.length);
  const step = direction < 0 ? -1 : 1;
  for (let p = start; p >= 0 && p < total; p += step) {
    if (occ[p]) return p;
  }
  return -1;
}

function snapToContentPage(index, direction = 1) {
  const clamped = Math.max(0, Math.min(state.pages - 1, index));
  const occ = state.pageOccupancy || [];
  if (!occ.some(Boolean)) return clamped;
  const dir = direction < 0 ? -1 : 1;
  for (let p = clamped; p >= 0 && p < state.pages; p += dir) {
    if (occ[p]) return p;
  }
  for (let p = clamped - dir; p >= 0 && p < state.pages; p -= dir) {
    if (occ[p]) return p;
  }
  return clamped;
}

/* Pick the next section to try when the current one is entirely blank.
   Remembers visited blank sections so a book with only empty sections cannot
   loop forever; if the chosen direction runs out, reverses once. */
function nextSectionForBlankSkip(section, direction) {
  const visited = state.blankSkipVisited || (state.blankSkipVisited = new Set());
  visited.add(section);
  const total = state.sectionCount || 0;
  const scan = (dir) => {
    for (let s = section + dir; s >= 0 && s < total; s += dir) {
      if (!visited.has(s)) return s;
    }
    return -1;
  };
  const dir = direction < 0 ? -1 : 1;
  let candidate = scan(dir);
  let candidateDir = dir;
  if (candidate < 0) {
    candidate = scan(-dir);
    candidateDir = -dir;
  }
  return candidate >= 0 ? { section: candidate, direction: candidateDir } : null;
}

function fixedPageTransform() {
  const fixed = state.fixedPageLayout;
  if (!fixed || !(fixed.width > 0) || !(fixed.height > 0)) return '';
  const scale = Math.min(state.contentWidth / fixed.width, state.contentHeight / fixed.height);
  return `translateX(${-state.page * fixed.width * scale}px) scale(${scale})`;
}

function syncPagePosition() {
  if (state.fixedPageLayout) {
    state.pageEl.scrollLeft = isFixedMultiPage() ? 0 : state.page * state.step;
    state.flowEl.style.transform = fixedPageTransform();
  } else {
    state.pageEl.scrollLeft = state.page * state.step;
  }
}

/* Fixed-layout sections usually hold one page, but some producers pack
   several pages into a single XHTML separated by EPUB3 pagebreak markers.
   Split those at direct-child markers into page canvases in the publisher's
   viewport coordinate space so each renders as its own fixed sheet. */
function splitFixedPages(flow) {
  if (!flow || !state.fixedPageLayout) return;
  const fixed = state.fixedPageLayout;
  const isMarker = (node) => {
    if (!node || node.nodeType !== 1) return false;
    const tokens = `${node.getAttribute('data-epub-type') || ''} ${node.getAttribute('data-role') || ''}`.toLowerCase().split(/\s+/);
    return tokens.includes('pagebreak') || tokens.includes('doc-pagebreak');
  };
  const nodes = Array.from(flow.childNodes);
  let hasMarker = false;
  for (const node of nodes) {
    if (isMarker(node)) {
      hasMarker = true;
      break;
    }
  }
  if (!hasMarker) return;
  const groups = [];
  let current = [];
  const flush = () => {
    if (current.some((node) => node.nodeType === 1 || (node.nodeType === 3 && node.nodeValue.trim()))) {
      groups.push(current);
    }
    current = [];
  };
  for (const node of nodes) {
    if (isMarker(node)) {
      flush();
      continue;
    }
    current.push(node);
  }
  flush();
  if (groups.length <= 1) {
    for (const node of nodes) {
      if (isMarker(node)) node.remove();
    }
    return;
  }
  fixed.pageCount = groups.length;
  flow.replaceChildren();
  groups.forEach((group, index) => {
    const canvas = document.createElement('div');
    canvas.className = 'ul-fixed-page-canvas';
    canvas.dataset.ulyFixedPage = String(index + 1);
    canvas.style.position = 'absolute';
    canvas.style.top = '0';
    canvas.style.left = `${index * fixed.width}px`;
    canvas.style.width = `${fixed.width}px`;
    canvas.style.height = `${fixed.height}px`;
    canvas.style.overflow = 'hidden';
    for (const node of group) canvas.appendChild(node);
    flow.appendChild(canvas);
  });
}

// ---------------------------------------------------------------------------
// Location / anchors (DOM path index + UTF-16 offset)
// ---------------------------------------------------------------------------

function columnOfRect(rect) {
  if (!rect || (rect.width < 0.5 && rect.height < 0.5)) return -1;
  const vp = state.pageEl.getBoundingClientRect();
  const x = rect.left - vp.left + state.pageEl.scrollLeft;
  return Math.max(0, Math.floor(x / state.step));
}

function columnOfRange(range) {
  const rects = Array.from(range.getClientRects());
  const rect = rects.find((r) => r.width > 0.5 && r.height > 0.5) || range.getBoundingClientRect();
  return columnOfRect(rect);
}

function textNodesOf(root) {
  const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
  const nodes = [];
  let node;
  while ((node = walker.nextNode())) {
    if (node.data.length > 0) nodes.push(node);
  }
  return nodes;
}

// Reuse one Range for character hit-testing: creating a new Range per
// character leaves thousands of live Ranges attached to the document.
// When a section is later replaced (paging into another section, or Esc
// returning to the library), WebKit updates every Range boundary on each
// node removal, which becomes quadratic and freezes the web content.
let charRange = null;

function charColumn(node, offset) {
  if (offset < 0 || offset >= node.data.length) return -1;
  if (!charRange) charRange = document.createRange();
  charRange.setStart(node, offset);
  charRange.setEnd(node, offset + 1);
  return columnOfRange(charRange);
}

function firstValidColumn(node) {
  for (let i = 0; i < node.data.length; i++) {
    const c = charColumn(node, i);
    if (c >= 0) return { offset: i, column: c };
  }
  return null;
}

function lastValidColumn(node) {
  for (let i = node.data.length - 1; i >= 0; i--) {
    const c = charColumn(node, i);
    if (c >= 0) return { offset: i, column: c };
  }
  return null;
}

function firstOffsetOnPage(node, page) {
  const first = firstValidColumn(node);
  if (!first) return -1;
  const last = lastValidColumn(node);
  if (!last || last.column < page || first.column > page) return -1;
  if (first.column === page) return first.offset;
  let lo = first.offset;
  let hi = last.offset;
  while (lo < hi) {
    const mid = (lo + hi) >> 1;
    const c = charColumn(node, mid);
    if (c < 0 || c < page) lo = mid + 1;
    else hi = mid;
  }
  for (let i = lo; i <= last.offset; i++) {
    if (charColumn(node, i) === page) return i;
  }
  return -1;
}

function captureAnchor(page) {
  const flow = state.flowEl;
  if (!flow) return null;
  const blocks = flow.children;
  for (let b = 0; b < blocks.length; b++) {
    const nodes = textNodesOf(blocks[b]);
    let base = 0;
    for (const node of nodes) {
      const offset = firstOffsetOnPage(node, page);
      if (offset >= 0) {
        return { kind: 'dom_point', path: [b], utf16_offset: base + offset, affinity: 'after' };
      }
      base += node.data.length;
    }
  }
  return null;
}

function columnOfDomPoint(anchor) {
  const flow = state.flowEl;
  if (!flow) return null;
  const blockIndex = anchor.path && anchor.path.length ? anchor.path[anchor.path.length - 1] : -1;
  const block = flow.children[blockIndex];
  if (!block) return null;
  const nodes = textNodesOf(block);
  let remaining = anchor.utf16_offset || 0;
  for (const node of nodes) {
    if (remaining < node.data.length) {
      let offset = remaining;
      for (let tries = 0; tries < 8 && offset <= node.data.length; tries++, offset++) {
        const start = Math.min(offset, node.data.length - 1);
        const c = charColumn(node, start);
        if (c >= 0) return c;
      }
      return null;
    }
    remaining -= node.data.length;
  }
  return null;
}

function columnOfNamed(id) {
  const flow = state.flowEl;
  if (!flow) return null;
  let el = null;
  try {
    el = flow.querySelector(`#${window.CSS && CSS.escape ? CSS.escape(id) : id}`);
  } catch (_err) {
    el = null;
  }
  if (!el) return null;
  const rects = Array.from(el.getClientRects()).filter((r) => r.width > 0.5 && r.height > 0.5);
  const rect = rects[0] || el.getBoundingClientRect();
  const c = columnOfRect(rect);
  return c >= 0 ? c : null;
}

function locateAnchor(anchor) {
  if (!anchor) return null;
  switch (anchor.kind) {
    case 'start':
      return 0;
    case 'end':
      return Math.max(0, state.pages - 1);
    case 'named':
      return columnOfNamed(anchor.id);
    case 'dom_point': {
      const c = columnOfDomPoint(anchor);
      if (c != null) return c;
      // If DOM path fails, try the optional last valid column? Fall back to null.
      return null;
    }
    default:
      return null;
  }
}

// ---------------------------------------------------------------------------
// Pagination / section rendering
// ---------------------------------------------------------------------------

function visibleNamedAnchor() {
  const flow = state.flowEl;
  const pageEl = state.pageEl;
  if (!flow || !pageEl) return null;
  const candidates = flow.querySelectorAll('[id]');
  const pageRect = pageEl.getBoundingClientRect();
  let best = null;
  for (const el of candidates) {
    if (!el.id) continue;
    const rects = Array.from(el.getClientRects()).filter((r) => r.width > 0.5 || r.height > 0.5);
    const rect = rects[0] || el.getBoundingClientRect();
    if (!rect || (rect.width < 0.5 && rect.height < 0.5)) continue;
    const intersects = rect.right > pageRect.left + 0.5 && rect.left < pageRect.right - 0.5 && rect.bottom > pageRect.top + 0.5 && rect.top < pageRect.bottom - 0.5;
    if (!intersects) continue;
    const left = rect.left - pageRect.left;
    const top = rect.top - pageRect.top;
    if (!best || top < best.top - 1 || (Math.abs(top - best.top) <= 1 && left < best.left)) {
      best = { id: el.id, top, left };
    }
  }
  return best ? best.id : null;
}

function updateCurrentFragment() {
  state.currentFragment = visibleNamedAnchor();
}

function scrollToPage(index, opts = {}) {
  if (!state.currentSectionReady) return;
  let target = Math.max(0, Math.min(state.pages - 1, index));
  if (opts.snapToContent !== false) {
    const direction = opts.direction || (target >= state.page ? 1 : -1);
    target = snapToContentPage(target, direction);
  }
  const changed = target !== state.page;
  state.page = target;
  syncPagePosition();
  if (opts.showIndicator !== false) updateIndicator();
  if (changed || opts.force) onPageSettled();
}

function relayoutWithAnchor(anchor) {
  if (!state.currentSectionReady) return;
  const previousPage = state.page;
  resetPdfPrefetch();
  applyMetrics(computeMetrics());
  fitMath(state.flowEl);
  applyImageLayout();
  void state.pageEl.offsetWidth;
  recomputePageLayout();
  let target = Math.min(previousPage, state.pages - 1);
  const located = anchor ? locateAnchor(anchor) : null;
  if (located != null) target = located;
  target = Math.max(0, Math.min(state.pages - 1, target));
  state.page = snapToContentPage(target, target >= previousPage ? 1 : -1);
  syncPagePosition();
  updateIndicator();
  onPageSettled();
  if (currentTocAnchors().length) scheduleTocPageNumbers();
}

function onPageSettled() {
  updateCurrentFragment();
  requestVisibleImages();
  scheduleReportLocation();
  syncTocActive(false);
}

function scheduleReportLocation() {
  window.clearTimeout(state.reportTimer);
  state.reportTimer = window.setTimeout(() => {
    if (!state.currentSectionReady) return;
    const anchor = captureAnchor(state.page) || { kind: 'start' };
    const counter = pageCounter();
    send({
      type: 'location_changed',
      generation: state.generation,
      book_id: state.bookId,
      location: { section: state.section, anchor },
      chapter_page: counter.current,
      chapter_pages: counter.total,
    });
    syncTocActive(false);
  }, 120);
}

function clearFlowForNewBook() {
  closeLightbox();
  resetPdfPrefetch();
  state.currentSectionReady = false;
  state.loadingSection = false;
  state.loadedImages.clear();
  state.inflightImages.clear();
  state.failedImages.clear();
  state.imageEls = [];
  state.imageIndex = new Map();
  state.pdfPageLayout = null;
  state.fixedPageLayout = null;
  state.pageOccupancy = [];
  state.loadDirection = 0;
  state.blankSkipVisited = null;
  state.layoutChangePending = false;
  state.pendingLayoutAnchor = null;
  state.resizePending = false;
  state.locationHistory = [];
  state.jumpHintShown = false;
  cancelTocMeasureJob();
  tocPageCache = { key: '', result: null };
  window.clearTimeout(state.resizeTimer);
  window.clearTimeout(state.reportTimer);
  window.clearTimeout(state.layoutSettleTimer);
  if (state.flowEl) {
    for (const img of state.flowEl.querySelectorAll('img[src], image[href]')) clearImageSrc(img);
    state.flowEl.replaceChildren();
    state.flowEl.classList.remove('is-fixed-page');
  }
  if (state.pageEl) state.pageEl.classList.remove('is-fixed-page');
  if (state.publisherStyle) state.publisherStyle.textContent = publisherStylesheet('');
}

// ---------------------------------------------------------------------------
// Start-page library (recent books + drag-to-favorite)
// ---------------------------------------------------------------------------

const MAX_RECENT_BOOKS = 10;
const MAX_FAVORITE_BOOKS = 50;
const STAR_PATH = 'm12 4.4 2.3 4.7 5.2.8-3.75 3.65.9 5.15L12 16.25 7.35 18.7l.9-5.15L4.5 9.9l5.2-.8L12 4.4Z';
const ICON_BOOK = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true" focusable="false"><path d="M12 6.6C10.3 5.3 8 4.6 4.8 4.6v12.9c3.2 0 5.5.7 7.2 2 1.7-1.3 4-2 7.2-2V4.6c-3.2 0-5.5.7-7.2 2Z"/><path d="M12 6.6v12.9"/></svg>';
const ICON_PDF = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true" focusable="false"><path d="M7 3.5h6.2L18 8.3v12.2H7Z"/><path d="M13.2 3.5v4.8H18"/><path d="M9.5 12h5M9.5 15.5h5"/></svg>';
const ICON_MARKDOWN = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true" focusable="false"><path d="M6.5 3.5H13l4.5 4.5v12.5h-11Z"/><path d="M13 3.5V8h4.5"/><path d="M12 11v6.2M9.4 14.6 12 17.2l2.6-2.6"/></svg>';
const ICON_TEXT = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true" focusable="false"><path d="M6.5 3.5h11v17h-11Z"/><path d="M9.5 8h5M9.5 12h5M9.5 16h3.2"/></svg>';
const ICON_EBOOK = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true" focusable="false"><path d="M5.5 5.6C5.5 4.4 6.4 3.5 7.6 3.5H18v14.8H7.6c-1.2 0-2.1.9-2.1 2.1Z"/><path d="M5.5 20.4c0-1.2.9-2.1 2.1-2.1H18"/><path d="M14.6 3.5v5.1l-1.8-1.1-1.8 1.1V3.5"/></svg>';
const BOOK_ICONS = {
  epub: ICON_BOOK,
  pdf: ICON_PDF,
  markdown: ICON_MARKDOWN,
  text: ICON_TEXT,
  mobi: ICON_EBOOK,
  azw3: ICON_EBOOK,
  file: ICON_TEXT,
};
const EMPTY_BOOK_ICON = ICON_BOOK;
const REMOVE_ICON = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" aria-hidden="true" focusable="false"><path d="M7 7l10 10M17 7 7 17"/></svg>';

function starIcon(filled) {
  return `<svg viewBox="0 0 24 24" fill="${filled ? 'currentColor' : 'none'}" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true" focusable="false"><path d="${STAR_PATH}"/></svg>`;
}

function iconForFormat(format) {
  return BOOK_ICONS[format] || BOOK_ICONS.file;
}

function closestFromEvent(event, selector) {
  const target = event.target;
  return target && target.closest ? target.closest(selector) : null;
}

function normalizeLibraryEntry(item) {
  if (!item || typeof item !== 'object') return null;
  const id = typeof item.id === 'string' ? item.id : '';
  if (!/^[0-9a-f]{16}$/.test(id)) return null;
  const name = typeof item.name === 'string' && item.name.trim() ? item.name.trim() : '未命名';
  const format = typeof item.format === 'string' && BOOK_ICONS[item.format] ? item.format : 'file';
  return { id, name, format };
}

function normalizeLibraryList(items, max) {
  if (!Array.isArray(items)) return [];
  const out = [];
  const seen = new Set();
  for (const item of items) {
    const entry = normalizeLibraryEntry(item);
    if (!entry || seen.has(entry.id)) continue;
    seen.add(entry.id);
    out.push(entry);
    if (out.length >= max) break;
  }
  return out;
}

function hideHomeToast() {
  window.clearTimeout(state.homeToastTimer);
  if (homeToast) homeToast.classList.remove('is-visible');
}

function showHomeToast(text) {
  if (!homeToast || !text) return;
  homeToast.textContent = text;
  homeToast.classList.add('is-visible');
  window.clearTimeout(state.homeToastTimer);
  state.homeToastTimer = window.setTimeout(() => homeToast.classList.remove('is-visible'), 2400);
}

function restoreLibraryFocus(key) {
  if (!key) return;
  const candidates = [key];
  if (key.startsWith('remove-action:')) {
    const id = key.slice('remove-action:'.length);
    candidates.push(`favorite-action:${id}`, `favorite-open:${id}`, `recent-open:${id}`);
  } else if (key.startsWith('favorite-action:')) {
    const id = key.slice('favorite-action:'.length);
    candidates.push(`recent-open:${id}`, `favorite-open:${id}`);
  } else if (key.startsWith('favorite-open:')) {
    const id = key.slice('favorite-open:'.length);
    candidates.push(`favorite-action:${id}`, `recent-open:${id}`);
  }
  for (const candidate of candidates) {
    const el = document.querySelector(`[data-focus-key="${candidate}"]`);
    if (el && el.offsetParent !== null) {
      el.focus({ preventScroll: true });
      return;
    }
  }
  if (openBtn && openBtn.offsetParent !== null) openBtn.focus({ preventScroll: true });
}

function makeBookRow(entry, { favoriteRow, isFavorite }) {
  const row = document.createElement('div');
  row.className = 'book-row';
  row.setAttribute('role', 'listitem');
  row.dataset.bookId = entry.id;
  if (!favoriteRow) row.draggable = true;
  if (state.pendingOpen && state.pendingOpen.source === 'library' && state.pendingOpen.id === entry.id) {
    row.classList.add('is-opening');
  }

  const open = document.createElement('button');
  open.type = 'button';
  open.className = 'book-open';
  open.dataset.openId = entry.id;
  open.dataset.focusKey = `${favoriteRow ? 'favorite-open' : 'recent-open'}:${entry.id}`;
  open.setAttribute('aria-label', `打开 ${entry.name}`);

  const icon = document.createElement('span');
  icon.className = 'book-icon';
  icon.dataset.format = entry.format;
  icon.innerHTML = iconForFormat(entry.format);

  const title = document.createElement('span');
  title.className = 'book-title';
  title.textContent = entry.name;
  open.append(icon, title);
  row.appendChild(open);

  if (favoriteRow) {
    const remove = document.createElement('button');
    remove.type = 'button';
    remove.className = 'book-action';
    remove.dataset.removeId = entry.id;
    remove.dataset.focusKey = `remove-action:${entry.id}`;
    remove.setAttribute('aria-label', `取消收藏 ${entry.name}`);
    remove.title = '取消收藏';
    remove.innerHTML = REMOVE_ICON;
    row.appendChild(remove);
  } else {
    const action = document.createElement('button');
    action.type = 'button';
    action.className = `book-action${isFavorite ? ' is-on' : ''}`;
    action.dataset.favoriteId = entry.id;
    action.dataset.focusKey = `favorite-action:${entry.id}`;
    action.setAttribute('aria-label', isFavorite ? `取消收藏 ${entry.name}` : `收藏 ${entry.name}`);
    action.setAttribute('aria-pressed', isFavorite ? 'true' : 'false');
    action.title = isFavorite ? '取消收藏' : '收藏';
    action.innerHTML = starIcon(isFavorite);
    row.appendChild(action);
  }
  return row;
}

function updateFavoriteDropCopy() {
  if (!favoriteDropTitle) return;
  const empty = state.library.favorites.length === 0;
  const dragOver = Boolean(state.draggingBookId) && favoriteZone && favoriteZone.classList.contains('is-dragover');
  favoriteDropTitle.textContent = dragOver ? '松开即可收藏' : (empty ? '把常读的书拖到这里' : '拖动书籍到这里收藏');
  if (favoriteDropHint) {
    favoriteDropHint.textContent = dragOver ? '松开鼠标即可加入收藏' : '从最近阅读中拖动即可收藏';
  }
}

function renderLibrary({ focusKey = null } = {}) {
  if (!recentList || !favoriteList) return;
  const recent = state.library.recent;
  const favorites = state.library.favorites;
  const favoriteIds = new Set(favorites.map((entry) => entry.id));

  recentList.replaceChildren();
  favoriteList.replaceChildren();

  if (recent.length === 0) {
    const empty = document.createElement('div');
    empty.className = 'shelf-empty';
    empty.innerHTML = EMPTY_BOOK_ICON;
    const title = document.createElement('p');
    title.className = 'empty-title';
    title.textContent = '还没有最近阅读';
    const hint = document.createElement('p');
    hint.textContent = '点击右上角“打开文件…”，读过的书会留在这里。';
    empty.append(title, hint);
    recentList.appendChild(empty);
  } else {
    for (const entry of recent) {
      recentList.appendChild(makeBookRow(entry, { favoriteRow: false, isFavorite: favoriteIds.has(entry.id) }));
    }
  }
  if (recentNote) recentNote.textContent = recent.length > 0 ? `${recent.length} 本` : '';

  for (const entry of favorites) {
    favoriteList.appendChild(makeBookRow(entry, { favoriteRow: true, isFavorite: true }));
  }
  const hasFavorites = favorites.length > 0;
  if (favoriteZone) favoriteZone.classList.toggle('has-empty', !hasFavorites);
  if (favoriteNote) favoriteNote.textContent = hasFavorites ? `${favorites.length} 本` : '';
  updateFavoriteDropCopy();
  restoreLibraryFocus(focusKey);
}

function onLibrarySnapshot(msg) {
  state.library = {
    recent: normalizeLibraryList(msg.recent, MAX_RECENT_BOOKS),
    favorites: normalizeLibraryList(msg.favorites, MAX_FAVORITE_BOOKS),
  };
  let focusKey = state.libraryFocusAfterSnapshot;
  state.libraryFocusAfterSnapshot = null;
  if (state.pendingOpen && state.pendingOpen.source === 'library') {
    const pending = state.pendingOpen;
    const exists = state.library.recent.some((entry) => entry.id === pending.id)
      || state.library.favorites.some((entry) => entry.id === pending.id);
    if (!exists) {
      if (!focusKey) focusKey = pending.focusKey || null;
      state.pendingOpen = null;
    }
  }
  if (homeView.classList.contains('hidden')) focusKey = null;
  renderLibrary({ focusKey });
}

function onLibraryNotice(msg) {
  const message = typeof msg.message === 'string' ? msg.message : '';
  if (!message) return;
  if (overlay.classList.contains('hidden') || homeView.classList.contains('hidden')) return;
  showHomeToast(message);
}

function requestLibraryOpen(id, focusKey) {
  if (!id || state.bookId != null) return;
  if (state.pendingOpen && state.pendingOpen.source === 'library') return;
  state.requestSeq += 1;
  state.pendingOpen = { requestId: state.requestSeq, id, source: 'library', focusKey: focusKey || null };
  send({ type: 'open_library_item', request_id: state.requestSeq, id });
  renderLibrary({ focusKey: focusKey || null });
}

function toggleFavoriteFromRecent(id) {
  if (!id || !state.library.recent.some((entry) => entry.id === id)) return;
  const isFavorite = state.library.favorites.some((entry) => entry.id === id);
  state.libraryFocusAfterSnapshot = `favorite-action:${id}`;
  if (isFavorite) {
    send({ type: 'favorite_remove', id });
    showHomeToast('已取消收藏');
  } else {
    send({ type: 'favorite_add', id });
    showHomeToast('已加入收藏');
  }
}

function onRecentListClick(event) {
  const action = closestFromEvent(event, 'button[data-favorite-id]');
  if (action) {
    toggleFavoriteFromRecent(action.dataset.favoriteId);
    return;
  }
  const open = closestFromEvent(event, 'button[data-open-id]');
  if (open) requestLibraryOpen(open.dataset.openId, open.dataset.focusKey || null);
}

function onFavoriteListClick(event) {
  const remove = closestFromEvent(event, 'button[data-remove-id]');
  if (remove) {
    const id = remove.dataset.removeId;
    state.libraryFocusAfterSnapshot = remove.dataset.focusKey || null;
    send({ type: 'favorite_remove', id });
    showHomeToast('已取消收藏');
    return;
  }
  const open = closestFromEvent(event, 'button[data-open-id]');
  if (open) requestLibraryOpen(open.dataset.openId, open.dataset.focusKey || null);
}

function clearLibraryDrag() {
  state.draggingBookId = null;
  if (favoriteZone) favoriteZone.classList.remove('is-dragover');
  for (const row of document.querySelectorAll('.book-row.is-dragging')) row.classList.remove('is-dragging');
  updateFavoriteDropCopy();
}

function onRecentDragStart(event) {
  const row = closestFromEvent(event, '.book-row[data-book-id]');
  if (!row) return;
  const id = row.dataset.bookId;
  if (!id || !state.library.recent.some((entry) => entry.id === id)) return;
  state.draggingBookId = id;
  if (event.dataTransfer) {
    event.dataTransfer.effectAllowed = 'copy';
    try {
      event.dataTransfer.setData('text/plain', id);
      event.dataTransfer.setData('application/x-uly-book', id);
    } catch (_) {
      // Some WebKit builds reject custom MIME types; state still tracks the drag.
    }
  }
  window.setTimeout(() => {
    if (state.draggingBookId === id && row.isConnected) row.classList.add('is-dragging');
  }, 0);
}

function onRecentDragEnd() {
  clearLibraryDrag();
}

function onFavoriteDragEnterOrOver(event) {
  if (!state.draggingBookId) return;
  event.preventDefault();
  if (event.dataTransfer) event.dataTransfer.dropEffect = 'copy';
  if (favoriteZone && !favoriteZone.classList.contains('is-dragover')) {
    favoriteZone.classList.add('is-dragover');
    updateFavoriteDropCopy();
  }
}

function onFavoriteDragLeave(event) {
  if (!state.draggingBookId || !favoriteZone) return;
  const rect = favoriteZone.getBoundingClientRect();
  const x = event.clientX;
  const y = event.clientY;
  if (x <= rect.left || x >= rect.right || y <= rect.top || y >= rect.bottom) {
    favoriteZone.classList.remove('is-dragover');
    updateFavoriteDropCopy();
  }
}

function onFavoriteDrop(event) {
  if (!state.draggingBookId) return;
  event.preventDefault();
  const id = state.draggingBookId;
  clearLibraryDrag();
  if (!state.library.recent.some((entry) => entry.id === id)) return;
  const already = state.library.favorites.some((entry) => entry.id === id);
  state.libraryFocusAfterSnapshot = null;
  send({ type: 'favorite_add', id });
  showHomeToast(already ? '已在收藏中' : '已加入收藏');
}

async function onBookOpened(msg) {
  state.generation = msg.generation;
  state.bookId = msg.book_id;
  state.pendingOpen = null;
  state.section = null;
  state.sectionCount = msg.section_count || 0;
  state.toc = normalizeToc(msg.info && msg.info.toc);
  state.tocOpen = false;
  state.tocQuery = '';
  resetTocEditorState();
  state.tocRules = normalizeTocRules(msg.toc_rules);
  state.format = msg.format || '';
  state.isPdf = String(state.format).toUpperCase() === 'PDF';
  state.saveEpub3Pending = false;
  state.saveEpub3RequestId = 0;
  state.printPending = false;
  state.printRequestId = 0;
  state.pdfPageLayout = null;
  state.fixedPageLayout = null;
  state.page = 0;
  state.pages = 1;
  state.pageOccupancy = [];
  state.loadDirection = 1;
  state.blankSkipVisited = new Set();
  if (msg.settings) {
    state.settings = mergeSettings(msg.settings);
    syncSettingsControls();
  }
  applyThemeStyle(msg.theme);
  if (msg.typography_plan) applyTypographyPlan(msg.typography_plan);
  await ensureShadow();
  await state.readerReady;
  clearFlowForNewBook();
  hideOverlay();
  closeToc({ restoreFocus: false });
  updateTocToggleVisibility();
  updateSaveEpub3Visibility();
  updatePrintVisibility();
  updateTxtTocEditorUi();
  renderTocList();
  state.loadingSection = true;
  state.section = msg.start;
  state.currentFragment = null;
  send({ type: 'load_section', generation: state.generation, book_id: state.bookId, section: msg.start, target: null });
}

function onOpenFailed(msg) {
  const error = msg.error || { message: '无法打开这本书。', hint: null };
  if (state.currentSectionReady) {
    notify(error.message || '无法打开这本书');
    return;
  }
  const pending = state.pendingOpen;
  if (pending && pending.source === 'library' && pending.requestId === msg.request_id) {
    state.pendingOpen = null;
    state.libraryFocusAfterSnapshot = null;
    renderLibrary({ focusKey: pending.focusKey || null });
    showHomeToast(error.message || '无法打开这本书');
    return;
  }
  state.pendingOpen = null;
  showOverlay('无法打开这本书', error.message || '文件可能已损坏，或不是受支持的文件。', error.hint || '按 ⌘O 或点击下方按钮选择其他文件。');
  errorOpenBtn.textContent = '选择其他文件…';
}

function showMainPage() {
  clearFlowForNewBook();
  state.bookId = null;
  state.section = null;
  state.sectionCount = 0;
  state.toc = [];
  state.tocOpen = false;
  state.tocQuery = '';
  resetTocEditorState();
  state.currentFragment = null;
  state.format = '';
  state.isPdf = false;
  state.saveEpub3Pending = false;
  state.saveEpub3RequestId = 0;
  state.printPending = false;
  state.printRequestId = 0;
  state.pdfPageLayout = null;
  state.fixedPageLayout = null;
  state.page = 0;
  state.pages = 1;
  state.loadingSection = false;
  if (saveOptions) saveOptions.classList.add('hidden');
  closeToc({ restoreFocus: false });
  updateTocToggleVisibility();
  updateSaveEpub3Visibility();
  updatePrintVisibility();
  updateTxtTocEditorUi();
  renderTocList();
  indicator.classList.remove('is-visible');
  window.clearTimeout(state.indicatorTimer);
  state.pendingOpen = null;
  hideHomeToast();
  errorView.classList.add('hidden');
  homeView.classList.remove('hidden');
  errorOpenBtn.textContent = '打开文件…';
  overlay.classList.remove('hidden');
  renderLibrary();
}

function closeBookToMainPage() {
  if (state.bookId == null) {
    // Already on the main page: Esc has nothing to close and must not quit.
    return;
  }
  const generation = state.generation;
  const bookId = state.bookId;
  showMainPage();
  send({ type: 'close_book', generation, book_id: bookId });
}

function onBookClosed() {
  showMainPage();
}

let tocMeasureHost = null;
let tocMeasureShadow = null;
let tocMeasurePage = null;
let tocMeasureFlow = null;
let tocMeasurePubStyle = null;
let tocMeasureReady = null;
let tocMeasureJob = null;
let tocPageCache = { key: '', result: null };

const TOC_INLINE_TAGS = new Set([
  'A', 'ABBR', 'B', 'BDI', 'BDO', 'BIG', 'CITE', 'CODE', 'DATA', 'DEL', 'DFN',
  'EM', 'FONT', 'I', 'INS', 'KBD', 'LABEL', 'MARK', 'Q', 'RB', 'RP', 'RT',
  'RTC', 'RUBY', 'S', 'SAMP', 'SMALL', 'SPAN', 'STRIKE', 'STRONG', 'SUB',
  'SUP', 'TIME', 'TT', 'U', 'VAR', 'WBR',
]);

/* A body-text TOC entry is a standalone block-level link, not a link embedded
   in a sentence, a footnote marker, or a backlink. */
function anchorLooksLikeTocEntry(a, root) {
  if (!a || !a.matches) return false;
  if (a.matches('[data-epub-type~="noteref"], [data-role~="doc-noteref"], [data-role~="doc-backlink"], .duokan-footnote')) return false;
  if (a.closest('sup, sub')) return false;
  if (a.querySelector('img[data-uly-note-ref]')) return false;
  let block = a.parentElement;
  let pathChild = a;
  while (block && block !== root && TOC_INLINE_TAGS.has(block.tagName)) {
    pathChild = block;
    block = block.parentElement;
  }
  if (!block || block === root) return false;
  for (const node of block.childNodes) {
    if (node === pathChild) continue;
    if (node.nodeType === Node.TEXT_NODE) {
      if (isMeaningfulText(node.nodeValue)) return false;
      continue;
    }
    if (node.nodeType !== Node.ELEMENT_NODE) continue;
    if (node.matches('ol, ul, dl, br, hr, a[data-uly-section]')) continue;
    if (isMeaningfulText(node.textContent || '')) return false;
  }
  return true;
}

function anchorHasTocCue(a, root) {
  for (let el = a.parentElement; el && el !== root; el = el.parentElement) {
    const label = `${el.id || ''} ${typeof el.className === 'string' ? el.className : ''}`;
    if (/(?:^|[-_\s])(?:toc|contents|catalog|catalogue|mulu)(?:$|[-_\s])|目录/i.test(label)) return true;
  }
  return false;
}

/* Some EPUBs ship a plain body-text TOC (for example calibre's
   <p class="toc-level"><a>…</a></p> lists) without epub:type="toc" or
   role="doc-toc". Recognize it when its standalone links closely mirror the
   publication TOC, while ignoring ordinary chapters full of inline links. */
function findBodyTocAnchors(root) {
  const toc = Array.isArray(state.toc) ? state.toc : [];
  if (!root || !toc.length) return [];
  const anchors = Array.from(root.querySelectorAll('a[data-uly-section]'));
  if (anchors.length < 2) return [];
  const standalone = anchors.filter((a) => anchorLooksLikeTocEntry(a, root));
  if (standalone.length < 2) return [];
  if (standalone.length / anchors.length < 0.8) return [];
  const expected = new Set();
  const tocSections = new Set();
  for (const item of toc) {
    const section = Number(item && item.section);
    if (!Number.isInteger(section)) continue;
    tocSections.add(section);
    expected.add(`${section}|${(item && item.fragment) || ''}`);
  }
  if (!tocSections.size) return [];
  const matched = new Set();
  let matchedAnchors = 0;
  let cued = 0;
  for (const a of standalone) {
    const section = Number(a.getAttribute('data-uly-section'));
    if (!Number.isInteger(section) || !tocSections.has(section)) continue;
    matchedAnchors += 1;
    matched.add(`${section}|${a.getAttribute('data-uly-fragment') || ''}`);
    if (anchorHasTocCue(a, root)) cued += 1;
  }
  if (matchedAnchors < 2) return [];
  const coverage = expected.size ? matched.size / expected.size : 0;
  const cuedToc = cued / standalone.length >= 0.8;
  if (coverage >= 0.5 || cuedToc) return standalone;
  return [];
}

function tocAnchorsIn(root) {
  if (!root) return [];
  const nav = root.querySelector('nav[data-epub-type~="toc"], nav[data-role="doc-toc"]');
  if (nav) return Array.from(nav.querySelectorAll('a[data-uly-section]'));
  return findBodyTocAnchors(root);
}

function currentTocAnchors() {
  return tocAnchorsIn(state.flowEl);
}

function decorateTocLinks(anchors) {
  if (!anchors) return;
  for (const a of anchors) {
    a.classList.add('ul-toc-entry');
    if (a.querySelector('.ul-toc-page')) continue;
    const label = document.createElement('span');
    label.className = 'ul-toc-label';
    while (a.firstChild) label.appendChild(a.firstChild);
    const leader = document.createElement('span');
    leader.className = 'ul-toc-leader';
    leader.setAttribute('aria-hidden', 'true');
    const page = document.createElement('span');
    page.className = 'ul-toc-page';
    page.setAttribute('aria-hidden', 'true');
    a.appendChild(label);
    a.appendChild(leader);
    a.appendChild(page);
  }
}

function tocLayoutKey() {
  const s = state.settings || {};
  const o = s.typography_overrides || {};
  return [
    state.bookId, state.generation, state.sectionCount,
    state.theme && state.theme.id,
    state.contentWidth, state.contentHeight, state.gap, state.step, state.effectiveFontSize,
    s.font, s.font_size_px, s.line_height, s.paragraph_gap_em, s.letter_spacing_em,
    s.background, s.color_mode, s.paragraph_indent_em, s.text_align,
    o.font, o.line_height, o.paragraph_gap, o.paragraph_indent, o.text_align, o.letter_spacing,
    state.typographyPlan ? JSON.stringify(state.typographyPlan) : '',
  ].join('|');
}

function cancelTocMeasureJob() {
  if (tocMeasureJob) tocMeasureJob.cancelled = true;
  tocMeasureJob = null;
}

function ensureTocMeasureShadow() {
  if (tocMeasureReady) return tocMeasureReady;
  tocMeasureHost = document.createElement('div');
  tocMeasureHost.id = 'toc-measure-host';
  tocMeasureHost.setAttribute('aria-hidden', 'true');
  tocMeasureHost.style.cssText = 'position:fixed;left:-100000px;top:0;width:1px;height:1px;overflow:visible;pointer-events:none;z-index:-1;';
  document.body.appendChild(tocMeasureHost);
  const shadow = tocMeasureHost.attachShadow({ mode: 'open' });
  tocMeasureShadow = shadow;
  const link = document.createElement('link');
  link.rel = 'stylesheet';
  link.href = '/app/css/reader.css';
  tocMeasurePubStyle = document.createElement('style');
  tocMeasurePubStyle.id = 'toc-measure-pub';
  tocMeasurePage = document.createElement('div');
  tocMeasurePage.className = 'ul-page';
  tocMeasurePage.id = 'toc-measure-page';
  tocMeasureFlow = document.createElement('div');
  tocMeasureFlow.className = 'ul-flow';
  tocMeasureFlow.id = 'toc-measure-flow';
  tocMeasurePage.appendChild(tocMeasureFlow);
  shadow.appendChild(link);
  shadow.appendChild(tocMeasurePubStyle);
  shadow.appendChild(tocMeasurePage);
  tocMeasureReady = new Promise((resolve) => {
    if (link.sheet) { resolve(); return; }
    let settled = false;
    const done = () => { if (!settled) { settled = true; resolve(); } };
    link.addEventListener('load', done, { once: true });
    link.addEventListener('error', done, { once: true });
    window.setTimeout(done, 1500);
  });
  return tocMeasureReady;
}

function applyPlanVarsToElement(el, plan, fontSizePx) {
  if (!el || !plan) return;
  const stacks = plan.font_stacks || {};
  const set = (name, value) => { if (value != null && value !== '') el.style.setProperty(name, value); };
  if (stacks.latin_cjk) set('--font-serif', stacks.latin_cjk);
  if (stacks.traditional) set('--font-hant', stacks.traditional);
  if (stacks.quote) set('--font-kai', stacks.quote);
  if (stacks.mono) set('--font-mono', stacks.mono);
  set('--line-height', String(plan.line_height));
  set('--para-gap', `${plan.paragraph_gap_em}em`);
  set('--indent', `${plan.paragraph_indent_em}em`);
  set('--letter-spacing', `${plan.letter_spacing_em || 0}em`);
  set('--body-align', plan.text_align || 'start');
  set('--line-break', plan.line_break || 'auto');
  set('--hyphens', plan.hyphens || 'manual');
  set('--hanging-punctuation', plan.hanging_punctuation ? 'allow-end' : 'none');
  if (Number.isFinite(fontSizePx) && fontSizePx > 0) set('--font-size', `${fontSizePx}px`);
}

function measureImageLayoutApprox(flow, m) {
  const dpr = window.devicePixelRatio || 1;
  const em = m.fontSize;
  const colW = m.contentW;
  const pageH = m.contentH;
  for (const img of flow.querySelectorAll('img[data-uly-res]')) {
    const nw = Number(img.getAttribute('data-uly-nw')) || 600;
    const nh = Number(img.getAttribute('data-uly-nh')) || 400;
    const ratio = nw / Math.max(1, nh);
    const vector = img.getAttribute('data-uly-svg') === '1' || img.getAttribute('data-uly-media') === 'vector';
    const mathImage = img.getAttribute('data-uly-math') === '1';
    const maxH = Math.max(48, pageH - 3.7 * em);
    const fitH = mathImage ? maxH : Math.min(maxH, Math.max(48, pageH * 0.42));
    const fitW = Math.max(1, Math.min(colW, fitH * ratio));
    const aw = parseImageHintPx(img.getAttribute('data-uly-aw'), colW);
    const ah = parseImageHintPx(img.getAttribute('data-uly-ah'), pageH);
    let hintW = aw != null ? aw : ah != null ? ah * ratio : null;
    if (hintW == null) hintW = fitW;
    let targetW = Math.min(hintW, fitW);
    if (!vector) targetW = Math.min(targetW, (nw * 2) / dpr);
    targetW = Math.max(1, targetW);
    const targetH = Math.max(1, targetW / ratio);
    img.style.setProperty('--uly-w', `${targetW}px`);
    img.style.setProperty('--uly-h', `${targetH}px`);
  }
}

async function measureTocSection(doc, plan, neededFragments) {
  await ensureTocMeasureShadow();
  const m = computeMetrics();
  const page = tocMeasurePage;
  const flow = tocMeasureFlow;
  tocMeasurePubStyle.textContent = publisherStylesheet(doc.css || '');
  flow.className = 'ul-flow';
  const overrides = (plan && plan.user_overrides) || {};
  flow.classList.toggle('ul-user-font', Boolean(overrides.font));
  flow.classList.toggle('ul-user-line-height', Boolean(overrides.line_height));
  flow.classList.toggle('ul-user-gap', Boolean(overrides.paragraph_gap));
  flow.classList.toggle('ul-user-indent', Boolean(overrides.paragraph_indent));
  flow.classList.toggle('ul-user-align', Boolean(overrides.text_align));
  flow.classList.toggle('ul-user-letter-spacing', Boolean(overrides.letter_spacing));
  const colorMode = (state.settings && state.settings.color_mode) || 'publisher';
  flow.classList.toggle('ul-theme-colors', colorMode === 'theme');
  flow.setAttribute('lang', doc.lang || 'und');
  flow.setAttribute('dir', doc.dir || 'ltr');
  applyPlanVarsToElement(flow, plan || state.typographyPlan, m.fontSize);
  flow.innerHTML = doc.html || '';
  decorateTocLinks(tocAnchorsIn(flow));
  for (const a of flow.querySelectorAll('a[data-uly-section]')) a.removeAttribute('href');
  await ensurePublisherFontsLoaded(doc.css || '');
  await ensureFontLoaded(state.settings);
  highlightCodeBlocks(flow);
  wrapLatinRuns(flow);
  wrapHeadingKeeps(flow);
  measureImageLayoutApprox(flow, m);
  page.style.setProperty('position', 'absolute', 'important');
  page.style.setProperty('left', '0', 'important');
  page.style.setProperty('top', '0', 'important');
  page.style.setProperty('width', `${m.contentW}px`, 'important');
  page.style.setProperty('height', `${m.contentH}px`, 'important');
  page.style.setProperty('column-width', `${m.contentW}px`, 'important');
  page.style.setProperty('column-count', 'auto', 'important');
  page.style.setProperty('column-gap', `${m.gap}px`, 'important');
  page.style.setProperty('overflow', 'visible', 'important');
  flow.style.removeProperty('width');
  flow.style.setProperty('height', `${m.contentH}px`, 'important');
  void page.offsetWidth;
  const step = m.step > 0 ? m.step : 1;
  const pageRect = page.getBoundingClientRect();
  const contentW = Math.max(1, m.contentW || step);
  const occupied = [];
  scanVisualContent(flow, (rect) => {
    const x0 = rect.left - pageRect.left + (page.scrollLeft || 0);
    const x1 = x0 + rect.width;
    if (x1 <= 0.5) return;
    const first = Math.max(0, Math.floor(x0 / step));
    const last = Math.max(first, Math.floor((x1 - 0.5) / step));
    for (let col = first; col <= last; col++) {
      const colStart = col * step;
      if (x1 > colStart + 0.5 && x0 < colStart + contentW - 0.5) {
        while (occupied.length <= col) occupied.push(false);
        occupied[col] = true;
      }
    }
  });
  let lastContent = -1;
  for (let i = occupied.length - 1; i >= 0; i--) {
    if (occupied[i]) { lastContent = i; break; }
  }
  const pages = Math.max(1, lastContent + 1);
  const positions = {};
  if (neededFragments && neededFragments.size) {
    for (const id of neededFragments) {
      if (!id) continue;
      let el = null;
      try { el = flow.querySelector(`#${CSS.escape(id)}`); } catch (_err) { el = null; }
      if (!el) { positions[id] = 0; continue; }
      let rect = el.getClientRects && el.getClientRects()[0];
      if (!rect || !(rect.width > 0.5 || rect.height > 0.5)) rect = el.getBoundingClientRect();
      const local = Math.floor((rect.left - pageRect.left + (page.scrollLeft || 0)) / step);
      positions[id] = Math.max(0, Math.min(pages - 1, Number.isFinite(local) ? local : 0));
    }
  }
  return { pages, positions };
}

function applyTocPageNumbers(result) {
  const anchors = currentTocAnchors();
  if (!anchors.length || !result) return;
  for (const a of anchors) {
    const section = Number(a.getAttribute('data-uly-section'));
    const frag = a.getAttribute('data-uly-fragment') || '';
    const entry = result[section];
    const pageEl = a.querySelector('.ul-toc-page');
    if (!pageEl) continue;
    if (!entry) { pageEl.textContent = ''; continue; }
    const local = entry.positions[frag] != null ? entry.positions[frag] : 0;
    pageEl.textContent = String(entry.startPage + local);
  }
}

function scheduleTocPageNumbers() {
  const anchors = currentTocAnchors();
  if (!anchors.length) return;
  decorateTocLinks(anchors);
  const key = tocLayoutKey();
  if (tocPageCache.key === key && tocPageCache.result) {
    applyTocPageNumbers(tocPageCache.result);
    return;
  }
  if (tocMeasureJob && tocMeasureJob.key === key) return;
  cancelTocMeasureJob();
  if (!state.settings || state.isPdf || state.fixedPageLayout) return;
  const sectionCount = state.sectionCount || 0;
  if (sectionCount <= 0 || sectionCount > 200) return;
  const needed = new Map();
  for (const a of anchors) {
    const section = Number(a.getAttribute('data-uly-section'));
    const frag = a.getAttribute('data-uly-fragment') || '';
    if (!Number.isInteger(section) || section < 0 || section >= sectionCount) continue;
    if (!needed.has(section)) needed.set(section, new Set());
    if (frag) needed.get(section).add(frag);
  }
  const job = {
    key,
    generation: state.generation,
    bookId: state.bookId,
    nextSection: 0,
    totalPages: 0,
    result: {},
    needed,
    cancelled: false,
  };
  tocMeasureJob = job;
  requestTocMeasureSection(job);
}

function requestTocMeasureSection(job) {
  if (!job || job.cancelled) return;
  if (job.key !== tocLayoutKey()) { cancelTocMeasureJob(); return; }
  if (job.nextSection >= state.sectionCount) {
    tocPageCache = { key: job.key, result: job.result };
    tocMeasureJob = null;
    applyTocPageNumbers(job.result);
    return;
  }
  send({
    type: 'load_section',
    generation: state.generation,
    book_id: state.bookId,
    section: job.nextSection,
    target: null,
    layout_only: true,
  });
}

async function handleTocMeasureSection(msg) {
  const job = tocMeasureJob;
  if (!job || job.cancelled) return;
  if (msg.generation !== job.generation || msg.book_id !== job.bookId) return;
  if (job.key !== tocLayoutKey()) { cancelTocMeasureJob(); return; }
  const doc = msg.document;
  if (!doc || doc.section !== job.nextSection) return;
  const plan = msg.typography_plan || state.typographyPlan;
  try {
    const measured = await measureTocSection(doc, plan, job.needed.get(job.nextSection));
    if (!tocMeasureJob || tocMeasureJob !== job || job.cancelled) return;
    const startPage = job.totalPages + 1;
    job.result[job.nextSection] = { startPage, pages: measured.pages, positions: measured.positions };
    job.totalPages += measured.pages;
    job.nextSection += 1;
    requestTocMeasureSection(job);
  } catch (_err) {
    if (tocMeasureJob === job) cancelTocMeasureJob();
  }
}

async function onSectionReady(msg) {
  if (msg.generation !== state.generation || msg.book_id !== state.bookId) return;
  if (msg.layout_only) {
    await handleTocMeasureSection(msg);
    return;
  }
  state.loadingSection = false;
  await renderSection(msg);
}

function onSectionFailed(msg) {
  if (msg.generation !== state.generation || msg.book_id !== state.bookId) return;
  if (msg.layout_only) {
    if (tocMeasureJob) cancelTocMeasureJob();
    return;
  }
  state.loadingSection = false;
  updatePrintVisibility();
  const error = msg.error || { message: '这一章节无法显示。', hint: null };
  if (state.currentSectionReady) {
    notify(error.message || '这一章节无法显示');
  } else {
    showOverlay('这一章节无法显示', error.message || '内容可能已损坏或超出限制。', error.hint || '按 ⌘O 选择其他文件。');
  }
}

async function renderSection(msg) {
  const doc = msg.document;
  const target = msg.target || null;
  const generation = msg.generation;
  const bookId = msg.book_id;
  await ensureShadow();
  await state.readerReady;
  if (generation !== state.generation || bookId !== state.bookId) return;
  resetPdfPrefetch();

  // Tear down images from the previous section before replacing content.
  closeLightbox();
  for (const img of state.flowEl.querySelectorAll('img[src], image[href]')) clearImageSrc(img);
  state.loadedImages.clear();
  state.inflightImages.clear();
  state.failedImages.clear();
  state.imageEls = [];
  state.imageIndex = new Map();
  state.resizePending = false;
  window.clearTimeout(state.resizeTimer);

  state.section = doc.section;
  state.currentFragment = null;
  state.currentSectionReady = false;
  state.pageOccupancy = [];
  state.publisherStyle.textContent = publisherStylesheet(doc.css);
  state.flowEl.setAttribute('lang', doc.lang || 'und');
  state.flowEl.setAttribute('dir', doc.dir || 'ltr');
  state.flowEl.innerHTML = doc.html || '';
  const tocAnchors = currentTocAnchors();
  if (tocAnchors.length) decorateTocLinks(tocAnchors);
  markInlineImages();
  applyTypographyPlan(msg.typography_plan || state.typographyPlan);
  syncSettingsControls();
  for (const img of state.flowEl.querySelectorAll(IMAGE_RES_SELECTOR)) {
    if (!isSvgImage(img)) img.draggable = false;
    img.addEventListener('load', () => {
      img.classList.add('ul-img-loaded');
      img.classList.remove('ul-img-failed');
    });
    img.addEventListener('error', () => {
      img.classList.add('ul-img-failed');
      img.classList.remove('ul-img-loaded');
      const id = imgId(img);
      if (id != null) state.failedImages.add(id);
    });
  }
  rebuildImageIndex();
  highlightCodeBlocks(state.flowEl);
  wrapLatinRuns(state.flowEl);
  wrapHeadingKeeps(state.flowEl);
  state.pdfPageLayout = detectPdfPageLayout();
  const fixed = doc.fixed_page;
  state.fixedPageLayout = fixed && fixed.width > 0 && fixed.height > 0
    ? { aspectRatio: fixed.height / fixed.width, fullBleed: true, width: fixed.width, height: fixed.height, pageCount: 1 }
    : null;
  splitFixedPages(state.flowEl);
  state.flowEl.classList.toggle('is-fixed-page', Boolean(state.fixedPageLayout));
  if (state.pageEl) state.pageEl.classList.toggle('is-fixed-page', Boolean(state.fixedPageLayout));

  // Load publisher embedded fonts (from section CSS @font-face) and the selected
  // reading font before measuring pagination to reduce first-layout jumps.
  await ensurePublisherFontsLoaded(doc.css || '');
  await ensureFontLoaded(state.settings);
  if (generation !== state.generation || bookId !== state.bookId) return;

  applyMetrics(computeMetrics());
  fitMath(state.flowEl);
  applyImageLayout();
  void state.pageEl.offsetWidth;
  const hasContent = recomputePageLayout();
  const direction = state.loadDirection || (target && target.kind === 'end' ? -1 : 1);
  if (!hasContent) {
    // A section with no visible content (empty spine item, whitespace-only
    // markup, broken layout…) should never become a blank page the reader
    // must flip past: continue to the nearest non-empty section.
    const next = nextSectionForBlankSkip(state.section, direction);
    if (next) {
      loadSection(next.section, next.direction < 0 ? { kind: 'end' } : null, {
        direction: next.direction,
        continueSkip: true,
      });
      return;
    }
  }
  state.currentSectionReady = true;
  updatePrintVisibility();
  state.page = 0;
  let landingDirection = direction;

  if (target) {
    if (target.kind === 'end') {
      state.page = Math.max(0, state.pages - 1);
      landingDirection = -1;
    } else if (target.kind === 'start') {
      state.page = 0;
      landingDirection = 1;
    } else {
      const located = locateAnchor(target);
      if (located != null) {
        state.page = located;
        landingDirection = 1;
      }
    }
  }
  state.page = Math.max(0, Math.min(state.pages - 1, state.page));
  state.page = snapToContentPage(state.page, landingDirection);
  syncPagePosition();
  updateIndicator();
  onPageSettled();
  hideOverlay();
  if (state.tocOpen) syncTocActive(true);
  if (tocAnchors.length) scheduleTocPageNumbers();
}

// ---------------------------------------------------------------------------
// Image hydration
// ---------------------------------------------------------------------------

const SVG_NS = 'http://www.w3.org/2000/svg';
const XLINK_NS = 'http://www.w3.org/1999/xlink';
const IMAGE_RES_SELECTOR = 'img[data-uly-res], image[data-uly-res]';

function isSvgImage(el) {
  return Boolean(el) && el.namespaceURI === SVG_NS && String(el.localName || el.tagName || '').toLowerCase() === 'image';
}

function imageHasSrc(el) {
  if (isSvgImage(el)) return Boolean(el.getAttribute('href') || el.getAttributeNS(XLINK_NS, 'href'));
  return el.hasAttribute('src');
}

function clearImageSrc(el) {
  if (!el) return;
  if (isSvgImage(el)) {
    el.removeAttribute('href');
    el.removeAttributeNS(XLINK_NS, 'href');
  } else {
    el.removeAttribute('src');
  }
}

function imageIsLoaded(el) {
  if (isSvgImage(el)) return el.classList.contains('ul-img-loaded');
  return el.classList.contains('ul-img-loaded') || Boolean(el.complete && el.naturalWidth > 0);
}

function imgId(img) {
  const raw = img.getAttribute('data-uly-res');
  if (raw == null) return null;
  const id = Number(raw);
  return Number.isFinite(id) ? id : null;
}

function imageRequestWidth(img) {
  const px = Number(img.dataset.ulyDisplayPx);
  return Number.isFinite(px) && px > 0 ? Math.round(px) : 0;
}

function imageKey(id, width) {
  return `${id}:${width}`;
}

function imageResourceSrc(img) {
  const base = img.getAttribute('data-uly-src');
  if (!base) return null;
  const width = imageRequestWidth(img);
  return width > 0 ? `${base}?w=${width}` : base;
}

function rebuildImageIndex() {
  state.imageEls = [];
  state.imageIndex = new Map();
  if (!state.flowEl) return;
  const imgs = state.flowEl.querySelectorAll(IMAGE_RES_SELECTOR);
  for (const img of imgs) {
    state.imageEls.push(img);
    const id = imgId(img);
    if (id == null) continue;
    let list = state.imageIndex.get(id);
    if (!list) {
      list = [];
      state.imageIndex.set(id, list);
    }
    list.push(img);
  }
}

function requestVisibleImages() {
  if (!state.currentSectionReady) return;
  const imgs = state.imageEls;
  if (!imgs.length) {
    schedulePdfPrefetch();
    return;
  }
  const pageRect = state.pageEl.getBoundingClientRect();
  const widthsById = new Map();
  for (const img of imgs) {
    if (!img || !img.isConnected) continue;
    const id = imgId(img);
    if (id == null) continue;
    if (state.failedImages.has(id)) {
      clearImageSrc(img);
      continue;
    }
    const width = imageRequestWidth(img);
    const key = imageKey(id, width);
    if (state.loadedImages.has(key)) {
      if (!imageHasSrc(img)) setImageSrc(img);
      continue;
    }
    const r = img.getBoundingClientRect();
    const intersects = r.right > pageRect.left + 0.5 && r.left < pageRect.right - 0.5;
    if (intersects && !state.inflightImages.has(key) && !widthsById.has(id)) {
      widthsById.set(id, width);
    }
  }
  // Unload images more than one page away to let WebKit release decoded data.
  for (const img of imgs) {
    if (!img || !img.isConnected) continue;
    const id = imgId(img);
    if (id == null || !imageHasSrc(img)) continue;
    const r = img.getBoundingClientRect();
    const far = r.right < pageRect.left - state.step || r.left > pageRect.right + state.step;
    if (far && !state.printPending) {
      const key = imageKey(id, imageRequestWidth(img));
      clearImageSrc(img);
      img.classList.remove('ul-img-loaded');
      state.loadedImages.delete(key);
    }
  }
  if (widthsById.size) {
    const entries = Array.from(widthsById.entries()).slice(0, 32);
    const ids = [];
    const widths = {};
    for (const [id, width] of entries) {
      ids.push(id);
      widths[id] = width;
      // Drop any stale inflight key for this id (e.g. width changed after relayout).
      for (const key of Array.from(state.inflightImages)) {
        if (key === String(id) || key.startsWith(`${id}:`)) state.inflightImages.delete(key);
      }
      state.inflightImages.add(imageKey(id, width));
    }
    send({
      type: 'request_resources',
      generation: state.generation,
      book_id: state.bookId,
      ids,
      widths,
    });
  }
  schedulePdfPrefetch();
}

function resetPdfPrefetch() {
  window.clearTimeout(state.pdfPrefetchTimer);
  state.pdfPrefetchTimer = 0;
  state.pdfPrefetch = null;
}

/* Image-heavy PDF pages are rendered on demand in the worker. Once the
   current page has been requested, probe the next page's intrinsic aspect ratio
   and render it into the gateway at the exact device width it will need, so a
   forward flip is a cache hit instead of a full rasterize+encode wait. */
function schedulePdfPrefetch() {
  if (!state.isPdf || !state.currentSectionReady) return;
  const section = state.section;
  if (section == null || section + 1 >= state.sectionCount || state.loadingSection) return;
  const generation = state.generation;
  const bookId = state.bookId;
  const targetSection = section + 1;
  const token = `${generation}:${bookId}:${targetSection}`;
  if (state.pdfPrefetch && state.pdfPrefetch.token === token) return;
  window.clearTimeout(state.pdfPrefetchTimer);
  state.pdfPrefetchTimer = window.setTimeout(() => {
    state.pdfPrefetchTimer = 0;
    if (!state.isPdf || !state.currentSectionReady || state.loadingSection) return;
    if (state.generation !== generation || state.bookId !== bookId) return;
    if (state.section !== section || section + 1 >= state.sectionCount) return;
    if (state.pdfPrefetch && state.pdfPrefetch.token === token) return;
    state.pdfPrefetch = { token, generation, bookId, section: targetSection, requestedWidth: 0 };
    send({
      type: 'probe_section',
      generation,
      book_id: bookId,
      section: targetSection,
    });
  }, 0);
}

function onSectionProbed(msg) {
  if (msg.generation !== state.generation || msg.book_id !== state.bookId) return;
  if (!state.isPdf || !state.currentSectionReady || state.loadingSection) return;
  const prefetch = state.pdfPrefetch;
  if (!prefetch || prefetch.generation !== msg.generation || prefetch.bookId !== msg.book_id) return;
  if (prefetch.section !== msg.section) return;
  if (state.section == null || state.section + 1 !== msg.section) return;
  const nw = Number(msg.width);
  const nh = Number(msg.height);
  const resourceId = Number(msg.resource_id);
  if (!(Number.isFinite(nw) && nw > 0 && Number.isFinite(nh) && nh > 0 && Number.isFinite(resourceId))) return;
  const dpr = Math.max(1, window.devicePixelRatio || 1);
  const metrics = computePageMetrics(
    state.theme,
    state.fontSize,
    window.innerWidth,
    window.innerHeight,
    { aspectRatio: nh / nw, fullBleed: true },
    dpr,
    { edgeToEdge: state.focusMode },
  );
  const width = Math.max(1, Math.round(Math.max(1, metrics.contentW) * dpr));
  if (prefetch.requestedWidth) return;
  prefetch.requestedWidth = width;
  send({
    type: 'request_resources',
    generation: msg.generation,
    book_id: msg.book_id,
    ids: [resourceId],
    widths: { [resourceId]: width },
  });
}

async function preparePrintImages(generation, bookId) {
  const startedAt = performance.now();
  const timeoutMs = 8000;
  const requestedKeys = new Set();
  while (performance.now() - startedAt < timeoutMs) {
    if (generation !== state.generation || bookId !== state.bookId || !state.currentSectionReady) return;
    const imgs = Array.from(state.flowEl.querySelectorAll(IMAGE_RES_SELECTOR));
    let pending = false;
    const batch = [];
    const batchIds = new Set();
    for (const img of imgs) {
      const id = imgId(img);
      if (id == null) continue;
      if (state.failedImages.has(id) || img.classList.contains('ul-img-failed')) continue;
      const width = imageRequestWidth(img);
      const key = imageKey(id, width);
      if (state.loadedImages.has(key)) {
        if (!imageHasSrc(img)) setImageSrc(img);
        if (!imageIsLoaded(img)) pending = true;
        continue;
      }
      if (state.inflightImages.has(key)) {
        pending = true;
        continue;
      }
      if (requestedKeys.has(key)) {
        pending = true;
        continue;
      }
      if (batch.length < 32 && !batchIds.has(id)) {
        batchIds.add(id);
        batch.push({ id, width, key });
      }
    }
    if (batch.length) {
      const ids = [];
      const widths = {};
      for (const entry of batch) {
        ids.push(entry.id);
        widths[entry.id] = entry.width;
        state.inflightImages.add(entry.key);
        requestedKeys.add(entry.key);
      }
      send({
        type: 'request_resources',
        generation,
        book_id: bookId,
        ids,
        widths,
      });
      pending = true;
    }
    if (pending) {
      await new Promise((resolve) => window.setTimeout(resolve, 40));
      continue;
    }
    const decodes = [];
    for (const img of imgs) {
      if (!isSvgImage(img) && img.classList.contains('ul-img-loaded') && typeof img.decode === 'function') {
        decodes.push(img.decode().catch(() => {}));
      }
    }
    await Promise.all(decodes);
    return;
  }
}

function setImageSrc(img) {
  const src = imageResourceSrc(img);
  if (!src) return;
  if (isSvgImage(img)) {
    if (img.getAttribute('href') !== src) img.setAttribute('href', src);
    img.setAttributeNS(XLINK_NS, 'xlink:href', src);
    img.classList.add('ul-img-loaded');
    return;
  }
  if (img.getAttribute('src') !== src) img.src = src;
  if (img.complete && img.naturalWidth > 0) img.classList.add('ul-img-loaded');
}

function applyImageMediaMeta(img, meta) {
  if (isSvgImage(img)) return;
  if (img.closest('.uly-pdf-page')) {
    img.setAttribute('data-uly-media', 'photo');
    img.removeAttribute('data-uly-ink');
    img.removeAttribute('data-uly-mono');
    return;
  }
  if (state.fixedPageLayout) {
    img.removeAttribute('data-uly-media');
    img.removeAttribute('data-uly-ink');
    img.removeAttribute('data-uly-mono');
    return;
  }
  if (!meta || !meta.kind) return;
  img.setAttribute('data-uly-media', meta.kind);
  if (meta.ink) img.setAttribute('data-uly-ink', meta.ink);
  else img.removeAttribute('data-uly-ink');
  if (meta.mono) img.setAttribute('data-uly-mono', '1');
  else img.removeAttribute('data-uly-mono');
}

function onResourcesReady(msg) {
  if (msg.generation !== state.generation || msg.book_id !== state.bookId) return;
  const ready = new Set(msg.ready || []);
  const failed = new Set((msg.failed || []).map((f) => f.id));
  const readyWidths = msg.widths || {};
  const mediaById = new Map();
  for (const meta of msg.media || []) {
    const id = Number(meta && meta.id);
    if (Number.isFinite(id)) mediaById.set(id, meta);
  }
  const targets = new Set();
  for (const id of ready) targets.add(Number(id));
  for (const id of failed) targets.add(Number(id));
  for (const id of mediaById.keys()) targets.add(Number(id));
  if (targets.size === 0) return;
  // Clear stale inflight entries for targeted ids. A relayout can change an
  // image's requested width while an older width request is still in flight;
  // clearing only the current key would leak the old key and block capture.
  for (const key of Array.from(state.inflightImages)) {
    const sep = key.lastIndexOf(':');
    const kid = sep >= 0 ? Number(key.slice(0, sep)) : Number(key);
    if (targets.has(kid)) state.inflightImages.delete(key);
  }
  let needsRerequest = false;
  for (const id of targets) {
    const imgs = state.imageIndex.get(id);
    if (!imgs || !imgs.length) continue;
    for (const img of imgs) {
      if (!img || !img.isConnected) continue;
      if (mediaById.has(id)) applyImageMediaMeta(img, mediaById.get(id));
      const width = imageRequestWidth(img);
      const key = imageKey(id, width);
      const servedWidth = Number(readyWidths[String(id)]);
      if (ready.has(id) && Number.isFinite(servedWidth) && servedWidth === width) {
        state.loadedImages.add(key);
        setImageSrc(img);
      } else if (ready.has(id) && Number.isFinite(servedWidth)) {
        // Response was for a stale width after relayout; cache it and re-request current.
        state.loadedImages.add(imageKey(id, servedWidth));
        if (!state.loadedImages.has(key)) needsRerequest = true;
      } else if (ready.has(id)) {
        // Ready but width unknown: don't leave capture blocked; request current.
        needsRerequest = true;
      } else if (failed.has(id)) {
        state.failedImages.add(id);
        img.classList.add('ul-img-failed');
        img.classList.remove('ul-img-loaded');
        clearImageSrc(img);
      }
    }
  }
  if (needsRerequest) requestVisibleImages();
}

// ---------------------------------------------------------------------------
// Fullscreen image inspection (does not affect pagination)
// ---------------------------------------------------------------------------

function setLightboxActual(actual) {
  if (!state.lightboxOpen || !state.lightboxEl) return;
  state.lightboxActual = Boolean(actual);
  state.lightboxEl.classList.toggle('is-actual', state.lightboxActual);
  if (state.lightboxToggle) {
    state.lightboxToggle.textContent = state.lightboxActual ? '适应窗口' : '1:1 原始像素';
    state.lightboxToggle.setAttribute('aria-pressed', state.lightboxActual ? 'true' : 'false');
  }
  if (state.lightboxStage) {
    state.lightboxStage.scrollLeft = 0;
    state.lightboxStage.scrollTop = 0;
  }
}

function openLightbox(img) {
  if (!state.lightboxEl || !state.lightboxImg) return;
  let src = img.getAttribute('data-uly-src');
  if (!src) return;
  let nw = Number(img.getAttribute('data-uly-nw')) || img.naturalWidth || 600;
  let nh = Number(img.getAttribute('data-uly-nh')) || img.naturalHeight || 400;
  // Fixed-page sources (PDF / pre-paginated EPUB) are served as a device-width
  // render; inspect that render as-is instead of re-requesting the default
  // resolution from the base URL. Reflowable illustrations always open from the
  // untouched original so details stay available at native resolution.
  const fixedPage = Boolean(img.closest('.uly-pdf-page')) || Boolean(state.fixedPageLayout);
  if (fixedPage) {
    const current = img.currentSrc || img.getAttribute('src');
    if (current) src = current;
    if (img.complete && img.naturalWidth > 0 && img.naturalHeight > 0) {
      nw = img.naturalWidth;
      nh = img.naturalHeight;
    }
  }
  const dpr = Math.max(1, window.devicePixelRatio || 1);
  const mathImage = img.getAttribute('data-uly-math') === '1';
  const figure = img.closest('figure');
  const captionEl = figure ? figure.querySelector('figcaption') : null;
  const caption = (captionEl && captionEl.textContent ? captionEl.textContent.trim() : '') || img.getAttribute('alt') || '';
  const returnFocus = document.activeElement;
  try {
    if (state.lightboxCaption) state.lightboxCaption.textContent = caption;
    state.lightboxImg.setAttribute('alt', img.getAttribute('alt') || '');
    // Fit never upscales beyond one source pixel per device pixel; 1:1 shows
    // the source at native device-pixel density inside a scrollable stage.
    // Legacy raster math images are shown at their natural CSS size (1 source
    // px = 1 CSS px) so they match standalone rendering and stay readable.
    const fitScale = mathImage ? 1 : (1 / dpr);
    state.lightboxImg.style.setProperty('--uly-lb-max-w', `${(nw * fitScale).toFixed(2)}px`);
    state.lightboxImg.style.setProperty('--uly-lb-max-h', `${(nh * fitScale).toFixed(2)}px`);
    state.lightboxImg.style.setProperty('--uly-lb-actual-w', `${(nw * fitScale).toFixed(2)}px`);
    state.lightboxImg.style.setProperty('--uly-lb-actual-h', `${(nh * fitScale).toFixed(2)}px`);
    state.lightboxImg.src = src;
    state.lightboxEl.classList.remove('is-actual');
    state.lightboxEl.hidden = false;
    if (state.lightboxToggle) {
      state.lightboxToggle.textContent = '1:1 原始像素';
      state.lightboxToggle.setAttribute('aria-pressed', 'false');
    }
    if (state.lightboxStage) {
      state.lightboxStage.scrollLeft = 0;
      state.lightboxStage.scrollTop = 0;
    }
  } catch (err) {
    // Never leave lightboxOpen stuck with the overlay hidden: that would
    // swallow page-turn keys/wheel input until Esc resets the state.
    state.lightboxOpen = false;
    state.lightboxActual = false;
    state.lightboxEl.hidden = true;
    state.lightboxEl.classList.remove('is-actual');
    if (state.lightboxImg) state.lightboxImg.removeAttribute('src');
    state.lightboxReturnFocus = null;
    throw err;
  }
  state.lightboxReturnFocus = returnFocus;
  state.lightboxOpen = true;
  state.lightboxActual = false;
  if (state.lightboxClose) state.lightboxClose.focus();
}

function closeLightbox() {
  if (!state.lightboxEl) return;
  if (!state.lightboxOpen && state.lightboxEl.hidden) return;
  state.lightboxOpen = false;
  state.lightboxActual = false;
  state.lightboxEl.hidden = true;
  state.lightboxEl.classList.remove('is-actual');
  if (state.lightboxImg) {
    state.lightboxImg.removeAttribute('src');
    state.lightboxImg.style.removeProperty('--uly-lb-max-w');
    state.lightboxImg.style.removeProperty('--uly-lb-max-h');
    state.lightboxImg.style.removeProperty('--uly-lb-actual-w');
    state.lightboxImg.style.removeProperty('--uly-lb-actual-h');
  }
  const target = state.lightboxReturnFocus;
  state.lightboxReturnFocus = null;
  if (target && typeof target.focus === 'function') {
    try { target.focus(); } catch (_err) { /* ignore */ }
  }
}

// ---------------------------------------------------------------------------
// Navigation and input
// ---------------------------------------------------------------------------

function loadSection(section, target, opts = {}) {
  if (section < 0 || section >= state.sectionCount) return;
  resetPdfPrefetch();
  state.loadingSection = true;
  updatePrintVisibility();
  state.section = section;
  if (opts.continueSkip) {
    state.loadDirection = opts.direction || state.loadDirection || 1;
  } else {
    state.blankSkipVisited = new Set();
    state.loadDirection = Number(opts.direction) || (target && target.kind === 'end' ? -1 : 1);
  }
  send({
    type: 'load_section',
    generation: state.generation,
    book_id: state.bookId,
    section,
    target: target || null,
  });
}

function prevPage() {
  if (!state.currentSectionReady || state.loadingSection) return;
  const prev = findContentPage(state.page - 1, -1);
  if (prev >= 0) {
    scrollToPage(prev, { direction: -1 });
  } else if (state.section != null && state.section > 0) {
    loadSection(state.section - 1, { kind: 'end' }, { direction: -1 });
  }
}

function nextPage() {
  if (!state.currentSectionReady || state.loadingSection) return;
  const next = findContentPage(state.page + 1, 1);
  if (next >= 0) {
    scrollToPage(next, { direction: 1 });
  } else if (state.section != null && state.section < state.sectionCount - 1) {
    loadSection(state.section + 1, null, { direction: 1 });
  }
}

window.addEventListener('keydown', (event) => {
  if (isSaveOptionsOpen()) {
    if (event.key === 'Escape') {
      event.preventDefault();
      closeSaveOptions();
    } else if (event.key === 'Tab') {
      return;
    } else if (!(event.metaKey || event.ctrlKey || event.altKey)) {
      const tag = (event.target && event.target.tagName) ? event.target.tagName.toLowerCase() : '';
      if (!['button', 'input', 'select', 'textarea'].includes(tag) || event.key !== 'Enter') {
        event.preventDefault();
      }
    }
    return;
  }
  if (isCheckReportOpen()) {
    if (event.key === 'Escape') {
      event.preventDefault();
      closeCheckReport();
      return;
    }
    if (event.key === 'Tab') return;
    // Leave native copy/select shortcuts to the browser, but swallow everything
    // else so reading shortcuts (page turns, TOC, settings…) cannot fire behind
    // the modal.
    if (event.metaKey || event.ctrlKey || event.altKey) return;
    const target = event.target;
    const onControl = !!(target && target.closest && target.closest('button, input, select, textarea'));
    if (onControl && (event.key === 'Enter' || event.key === ' ' || event.key === 'Spacebar')) return;
    const scrollKeys = ['ArrowDown', 'ArrowUp', 'PageDown', 'PageUp', 'Home', 'End', ' ', 'Spacebar'];
    if (scrollKeys.includes(event.key) && checkReportBody) {
      event.preventDefault();
      const pageStep = Math.max(40, checkReportBody.clientHeight - 40);
      const isSpace = event.key === ' ' || event.key === 'Spacebar';
      let delta = 0;
      if (event.key === 'ArrowDown') delta = 40;
      else if (event.key === 'ArrowUp') delta = -40;
      else if (event.key === 'PageDown') delta = pageStep;
      else if (event.key === 'PageUp') delta = -pageStep;
      else if (isSpace) delta = event.shiftKey ? -pageStep : pageStep;
      if (event.key === 'Home') checkReportBody.scrollTop = 0;
      else if (event.key === 'End') checkReportBody.scrollTop = checkReportBody.scrollHeight;
      else checkReportBody.scrollTop += delta;
      return;
    }
    if (event.key === 'Enter') return;
    event.preventDefault();
    return;
  }
  if (event.metaKey && event.key === ',') {
    event.preventDefault();
    if (state.tocOpen) closeToc();
    if (state.settingsOpen) closeSettings();
    else openSettings();
    return;
  }
  if (event.metaKey && event.key.toLowerCase() === 'o') {
    event.preventDefault();
    if (state.settingsOpen) closeSettings();
    if (state.tocOpen) closeToc();
    requestOpen();
    return;
  }
  if (event.metaKey && event.key.toLowerCase() === 'p') {
    event.preventDefault();
    if (state.settingsOpen) closeSettings();
    if (state.tocOpen) closeToc();
    requestPrint();
    return;
  }
  if ((event.metaKey || event.ctrlKey) && event.altKey && !event.shiftKey && event.code === 'KeyF') {
    event.preventDefault();
    toggleFocusMode();
    return;
  }
  if (!event.metaKey && !event.ctrlKey && !event.altKey && (event.key === 't' || event.key === 'T')) {
    const tag = (event.target && event.target.tagName) ? event.target.tagName.toLowerCase() : '';
    const editable = tag === 'input' || tag === 'textarea' || tag === 'select' || (event.target && event.target.isContentEditable);
    if (!editable && state.bookId != null && state.toc.length > 0 && !state.lightboxOpen && !state.settingsOpen) {
      event.preventDefault();
      toggleToc();
      return;
    }
  }
  if (event.key === 'Escape') {
    event.preventDefault();
    if (checkReport && !checkReport.classList.contains('hidden')) {
      closeCheckReport();
    } else if (state.lightboxOpen) {
      closeLightbox();
    } else if (state.tocOpen) {
      closeToc();
    } else if (state.settingsOpen) {
      closeSettings();
    } else if (state.focusMode) {
      exitFocusMode();
    } else if (goBackInHistory()) {
      // Return from an internal link/footnote jump before leaving the book.
    } else if (state.bookId != null) {
      // While reading: leave the current book and return to the main page so
      // another book can be opened without relaunching the app.
      closeBookToMainPage();
    } else {
      // Already on the main page: Esc exits the application (host shows the
      // native 确定/取消 confirmation before quitting).
      send({ type: 'request_quit' });
    }
    return;
  }

  if (state.tocOpen && !event.metaKey && !event.ctrlKey && !event.altKey) {
    const targetTag = (event.target && event.target.tagName) ? event.target.tagName.toLowerCase() : '';
    const targetEditable = targetTag === 'input' || targetTag === 'textarea' || targetTag === 'select';
    if (!targetEditable && (event.key === 'ArrowDown' || event.key === 'ArrowUp')) {
      const buttons = tocList ? Array.from(tocList.querySelectorAll('button[data-toc-index]')) : [];
      if (buttons.length > 0) {
        event.preventDefault();
        const activeEl = document.activeElement;
        let idx = buttons.indexOf(activeEl);
        if (idx < 0) {
          idx = buttons.findIndex((b) => b.getAttribute('aria-current') === 'true');
          if (idx < 0) idx = event.key === 'ArrowDown' ? -1 : 0;
        }
        const next = event.key === 'ArrowDown'
          ? Math.min(buttons.length - 1, idx + 1)
          : Math.max(0, idx - 1);
        buttons[next].focus();
      }
      return;
    }
    if (event.key === 'Enter' && document.activeElement && document.activeElement.matches && document.activeElement.matches('#toc-filter')) {
      const first = tocList ? tocList.querySelector('button[data-toc-index]') : null;
      if (first) {
        event.preventDefault();
        const index = Number(first.dataset.tocIndex);
        if (Number.isFinite(index)) jumpToTocIndex(index);
      }
      return;
    }
  }
  if (!state.lightboxOpen && !state.settingsOpen && state.currentSectionReady && !event.metaKey && !event.ctrlKey && !event.altKey && event.key === 'Backspace') {
    const tag = (event.target && event.target.tagName) ? event.target.tagName.toLowerCase() : '';
    const editable = tag === 'input' || tag === 'textarea' || tag === 'select' || (event.target && event.target.isContentEditable);
    if (!editable && goBackInHistory()) {
      event.preventDefault();
      return;
    }
  }
  if (!state.lightboxOpen && !state.settingsOpen && state.currentSectionReady && event.metaKey && !event.ctrlKey && !event.altKey && event.key === '[') {
    if (goBackInHistory()) {
      event.preventDefault();
      return;
    }
  }
  if (state.lightboxOpen) return;
  if (state.tocOpen) return;
  if (state.settingsOpen) return;
  if (!state.currentSectionReady) return;
  if (event.metaKey || event.ctrlKey || event.altKey) return;
  switch (event.key) {
    case 'ArrowLeft':
    case 'PageUp':
      event.preventDefault();
      prevPage();
      break;
    case 'ArrowRight':
    case 'PageDown':
    case ' ':
    case 'Spacebar':
      event.preventDefault();
      if (event.shiftKey && event.key === ' ') prevPage();
      else nextPage();
      break;
    case 'Home':
      event.preventDefault();
      if (state.currentSectionReady && state.page !== 0) scrollToPage(0, { direction: 1 });
      break;
    case 'End':
      event.preventDefault();
      if (state.currentSectionReady && state.page !== state.pages - 1) scrollToPage(state.pages - 1, { direction: -1 });
      break;
    case '-':
    case '_':
      event.preventDefault();
      stepFontSize(-1);
      break;
    case '=':
    case '+':
      event.preventDefault();
      stepFontSize(1);
      break;
    case '0':
      event.preventDefault();
      resetFontSizeKey();
      break;
    default:
      break;
  }
});

let wheelAccum = 0;
let lastWheelTurn = 0;
window.addEventListener('wheel', (event) => {
  if (isCheckReportOpen()) {
    wheelAccum = 0;
    const target = event.target;
    const inReportBody = !!(target && target.closest && target.closest('#check-report-body'));
    // Only the modal report body itself may scroll; never let wheel/trackpad
    // input fall through to turn pages behind the dialog.
    if (!inReportBody) event.preventDefault();
    return;
  }
  if (state.settingsOpen || state.tocOpen) {
    // Let the TOC card's own scroll containers (list, settings, status) handle
    // wheel/trackpad input natively instead of blocking all scrolling.
    const target = event.target;
    const inTocCard = state.tocOpen && target && target.closest && target.closest('#toc-card');
    if (!inTocCard) event.preventDefault();
    return;
  }
  if (state.lightboxOpen) return;
  if (!state.currentSectionReady) return;
  event.preventDefault();
  const now = performance.now();
  if (now - lastWheelTurn < 420) return;
  const delta = Math.abs(event.deltaX) > Math.abs(event.deltaY) ? event.deltaX : event.deltaY;
  if (delta === 0) return;
  wheelAccum += delta;
  if (Math.abs(wheelAccum) >= 28) {
    if (wheelAccum > 0) nextPage();
    else prevPage();
    wheelAccum = 0;
    lastWheelTurn = now;
  }
}, { passive: false });

window.addEventListener('resize', () => {
  if (!state.currentSectionReady) return;
  state.resizePending = true;
  window.clearTimeout(state.resizeTimer);
  state.resizeTimer = window.setTimeout(() => {
    state.resizePending = false;
    if (!state.currentSectionReady) return;
    const next = computeMetrics();
    const same =
      Math.abs(next.pageW - state.pageWidth) < 0.5 &&
      Math.abs(next.pageH - state.pageHeight) < 0.5 &&
      Math.abs(next.contentW - state.contentWidth) < 0.5 &&
      Math.abs(next.contentH - state.contentHeight) < 0.5 &&
      Math.abs(next.fontSize - state.effectiveFontSize) < 0.01;
    if (same) return;
    const anchor = captureAnchor(state.page) || { kind: 'start' };
    relayoutWithAnchor(anchor);
  }, RESIZE_SETTLE_MS);
});

function pushLocationHistory() {
  if (!state.currentSectionReady || state.section == null) return;
  const anchor = captureAnchor(state.page) || { kind: 'start' };
  const last = state.locationHistory[state.locationHistory.length - 1];
  if (last && last.section === state.section && JSON.stringify(last.anchor) === JSON.stringify(anchor)) return;
  state.locationHistory.push({ section: state.section, anchor });
  if (state.locationHistory.length > 50) state.locationHistory.shift();
}

function notifyJumpBackHint() {
  if (state.jumpHintShown) return;
  state.jumpHintShown = true;
  notify('已跳转，按 Esc 返回');
}

function goBackInHistory() {
  if (!state.currentSectionReady || state.loadingSection) return false;
  const prev = state.locationHistory.pop();
  if (!prev) return false;
  if (prev.section === state.section) {
    const located = locateAnchor(prev.anchor);
    if (located != null) {
      scrollToPage(located);
      return true;
    }
  }
  loadSection(prev.section, prev.anchor || { kind: 'start' });
  return true;
}

function onFlowClick(event) {
  const anchor = event.target && event.target.closest ? event.target.closest('a[data-uly-section], a[data-uly-external]') : null;
  if (!anchor) {
    const img = event.target && event.target.closest ? event.target.closest('img[data-uly-res]') : null;
    if (img && img.classList.contains('ul-img-loaded') && !img.classList.contains('ul-img-failed')) {
      if (img.hasAttribute('data-uly-note-ref')) return;
      event.preventDefault();
      openLightbox(img);
    }
    return;
  }
  event.preventDefault();
  if (anchor.hasAttribute('data-uly-external')) {
    notify('外部链接未打开');
    return;
  }
  const section = Number(anchor.getAttribute('data-uly-section'));
  const frag = anchor.getAttribute('data-uly-fragment') || '';
  if (!Number.isFinite(section)) return;
  const target = frag ? { kind: 'named', id: frag } : { kind: 'start' };
  if (section === state.section && state.currentSectionReady) {
    const located = locateAnchor(target);
    if (located != null) {
      pushLocationHistory();
      scrollToPage(located);
      notifyJumpBackHint();
    }
    return;
  }
  if (!state.loadingSection) {
    pushLocationHistory();
    loadSection(section, target);
    notifyJumpBackHint();
  }
}

// ---------------------------------------------------------------------------
// Settings panel wiring + Boot
// ---------------------------------------------------------------------------

openBtn.addEventListener('click', () => requestOpen());
if (errorOpenBtn) errorOpenBtn.addEventListener('click', () => requestOpen());
if (recentList) {
  recentList.addEventListener('click', onRecentListClick);
  recentList.addEventListener('dragstart', onRecentDragStart);
  recentList.addEventListener('dragend', onRecentDragEnd);
}
if (favoriteList) favoriteList.addEventListener('click', onFavoriteListClick);
if (favoriteZone) {
  favoriteZone.addEventListener('dragenter', onFavoriteDragEnterOrOver);
  favoriteZone.addEventListener('dragover', onFavoriteDragEnterOrOver);
  favoriteZone.addEventListener('dragleave', onFavoriteDragLeave);
  favoriteZone.addEventListener('drop', onFavoriteDrop);
}
window.addEventListener('dragend', () => {
  if (state.draggingBookId) clearLibraryDrag();
});
window.addEventListener('dragover', (event) => {
  if (state.draggingBookId) event.preventDefault();
});
window.addEventListener('drop', (event) => {
  if (!state.draggingBookId) return;
  event.preventDefault();
  clearLibraryDrag();
});
if (tocToggle) tocToggle.addEventListener('click', toggleToc);
if (saveEpub3Btn) saveEpub3Btn.addEventListener('click', requestSaveEpub3);
if (printBtn) printBtn.addEventListener('click', requestPrint);
if (tocClose) tocClose.addEventListener('click', closeToc);
if (tocBackdrop) tocBackdrop.addEventListener('click', closeToc);
if (tocFilter) tocFilter.addEventListener('input', () => {
  state.tocQuery = tocFilter.value || '';
  renderTocList();
  syncTocActive(false);
});
if (tocList) tocList.addEventListener('click', (event) => {
  const btn = event.target && event.target.closest ? event.target.closest('button[data-toc-index]') : null;
  if (!btn || btn.disabled) return;
  const index = Number(btn.dataset.tocIndex);
  if (Number.isFinite(index)) jumpToTocIndex(index);
});
if (txtTocToggle) txtTocToggle.addEventListener('click', () => {
  if (state.bookId == null || !isTxtFormat()) return;
  state.txtTocSettingsOpen = !state.txtTocSettingsOpen;
  updateTxtTocEditorUi();
});
if (txtTocRule) txtTocRule.addEventListener('change', () => {
  state.tocRule = txtTocRule.value || '';
  clearTocPreviewOnEdit();
  updateTxtTocEditorUi();
  if (state.tocRule === 'custom' && txtTocRegex) txtTocRegex.focus();
});
if (txtTocRegex) txtTocRegex.addEventListener('input', () => {
  state.tocRegex = txtTocRegex.value || '';
  clearTocPreviewOnEdit();
});
if (txtTocMin) txtTocMin.addEventListener('input', () => {
  const v = Number(txtTocMin.value);
  if (Number.isFinite(v)) state.tocMin = v;
  clearTocPreviewOnEdit();
});
if (txtTocMax) txtTocMax.addEventListener('input', () => {
  const v = Number(txtTocMax.value);
  if (Number.isFinite(v)) state.tocMax = v;
  clearTocPreviewOnEdit();
});
if (txtTocPreview) txtTocPreview.addEventListener('click', requestTocPreview);
if (txtTocApply) txtTocApply.addEventListener('click', requestTocApply);
if (checkReportClose) checkReportClose.addEventListener('click', closeCheckReport);
if (checkReportBackdrop) checkReportBackdrop.addEventListener('click', closeCheckReport);
if (saveOptionsClose) saveOptionsClose.addEventListener('click', closeSaveOptions);
if (saveOptionsCancel) saveOptionsCancel.addEventListener('click', closeSaveOptions);
if (saveOptionsBackdrop) saveOptionsBackdrop.addEventListener('click', closeSaveOptions);
if (saveOptionsConfirm) saveOptionsConfirm.addEventListener('click', confirmSaveEpub3);
if (saveOptionsPreset) saveOptionsPreset.addEventListener('change', syncSaveOptionsFromPreset);
if (settingsClose) settingsClose.addEventListener('click', closeSettings);
if (settingsBackdrop) settingsBackdrop.addEventListener('click', closeSettings);
if (settingsReset) settingsReset.addEventListener('click', () => queueSettings({ ...DEFAULT_SETTINGS }));
if (fontSelect) fontSelect.addEventListener('change', () => queueSettings({ font: fontSelect.value }));
if (colorModeSelect) colorModeSelect.addEventListener('change', () => queueSettings({ color_mode: colorModeSelect.value }));
if (sizeInput) sizeInput.addEventListener('input', () => queueSettings({ font_size_px: Number(sizeInput.value) }));
if (lineInput) lineInput.addEventListener('input', () => queueSettings({ line_height: Number(lineInput.value) }));
if (gapInput) gapInput.addEventListener('input', () => queueSettings({ paragraph_gap_em: Number(gapInput.value) }));
if (trackInput) trackInput.addEventListener('input', () => queueSettings({ letter_spacing_em: Number(trackInput.value) }));

async function runDebugSelfTest() {
  const log = (m) => send({ type: 'debug_log', message: `dev: ${m}` });
  const wait = (ms) => new Promise((resolve) => window.setTimeout(resolve, ms));
  try {
    await wait(250);
    const cs = getComputedStyle(state.flowEl);
    const rcs = getComputedStyle(state.readerEl);
    log(`initial section=${state.section} page=${state.page}/${state.pages} bg=${state.theme.id} keeps=${state.flowEl.querySelectorAll('.ul-keep').length} imgs=${state.flowEl.querySelectorAll('img').length}`);
    log(`settings: ${JSON.stringify(state.settings)} fonts=${state.fonts.length} backgrounds=${state.backgrounds.length}`);
    const h2El = state.flowEl.querySelector('h2');
    const pEl = state.flowEl.querySelector('p');
    log(`computed bg=${rcs.backgroundColor} color=${rcs.color} font=${cs.fontFamily.slice(0, 46)} size=${cs.fontSize} line=${cs.lineHeight} tracking=${cs.letterSpacing} align=${cs.textAlign} h2=${h2El ? getComputedStyle(h2El).color + '/' + getComputedStyle(h2El).fontWeight + '/' + getComputedStyle(h2El).fontSize : 'none'} p=${pEl ? getComputedStyle(pEl).color + '/' + getComputedStyle(pEl).fontWeight : 'none'}`);
    log(`font faces: ${document.fonts ? Array.from(document.fonts).map((f) => `${f.family}:${f.status}`).join(' | ') : 'n/a'}`);
    const center = state.flowEl.querySelector('p.center');
    if (center) log(`p.center align=${getComputedStyle(center).textAlign} size=${getComputedStyle(center).fontSize}`);
    // Multi-page anchor preservation through font-size repagination.
    if (state.pages > 2) {
      nextPage();
      await wait(100);
      const a0 = captureAnchor(state.page) || { kind: 'start' };
      const pageBefore = state.page;
      queueSettings({ font_size_px: 21 });
      await wait(500);
      const located = locateAnchor(a0);
      log(`font reflow: before=${pageBefore + 1}/${state.pages} size=${state.fontSize} afterPage=${state.page + 1}/${state.pages} anchorAt=${located}`);
      queueSettings({ font_size_px: 20 });
      await wait(500);
    }
    const seen = [];
    while (state.page < state.pages - 1) {
      nextPage();
      await wait(90);
      seen.push(`p${state.page + 1}/${state.pages}`);
    }
    log(`turned pages: ${seen.join(',')}`);
    await wait(450);
    const imgs = Array.from(state.flowEl.querySelectorAll('img'));
    log(`images: ${imgs.map((im) => `${im.getAttribute('data-uly-res')}:${im.hasAttribute('src') ? 'src' : 'placeholder'}:${Math.round(im.getBoundingClientRect().width)}x${Math.round(im.getBoundingClientRect().height)}:natural=${im.naturalWidth}x${im.naturalHeight}:complete=${im.complete}`).join(',')}`);
    nextPage();
    await wait(550);
    const h2 = state.flowEl.querySelector('h2');
    log(`after boundary next: section=${state.section} page=${state.page + 1}/${state.pages} lang=${state.flowEl.getAttribute('lang')} h2=${h2 ? h2.textContent : 'none'}`);
    prevPage();
    await wait(550);
    log(`after boundary prev: section=${state.section} page=${state.page + 1}/${state.pages} h2=${state.flowEl.querySelector('h2')?.textContent}`);

    // Settings panel: open from menu message equivalent, change background, restore defaults.
    openSettings();
    log(`settings panel open: hidden=${settingsEl.classList.contains('hidden')} fontOptions=${fontSelect.options.length} swatches=${bgContainer.querySelectorAll('.swatch').length}`);
    queueSettings({ background: 'green' });
    await wait(450);
    log(`bg=green: theme=${state.theme.id} computed=${getComputedStyle(state.readerEl).backgroundColor}`);
    queueSettings({ ...DEFAULT_SETTINGS });
    await wait(500);
    queueSettings({ background: 'dark' });
    await wait(450);
    log(`bg=dark: theme=${state.theme.id} computed=${getComputedStyle(state.readerEl).backgroundColor} color=${getComputedStyle(state.readerEl).color}`);
    queueSettings({ ...DEFAULT_SETTINGS });
    await wait(500);
    log(`reset: settings=${JSON.stringify(state.settings)} bg=${getComputedStyle(state.readerEl).backgroundColor}`);
    // Choose the second bundled font and verify it loads and applies.
    queueSettings({ font: 'source-serif', line_height: 2.0, paragraph_gap_em: 0.8, letter_spacing_em: 0.05 });
    await wait(700);
    const cs2 = getComputedStyle(state.flowEl);
    log(`settings changed: ${JSON.stringify(state.settings)} line=${cs2.lineHeight} tracking=${cs2.letterSpacing} font=${cs2.fontFamily.slice(0, 46)} faces=${document.fonts ? Array.from(document.fonts).map((f) => `${f.family}:${f.status}`).join(' | ') : 'n/a'}`);
    queueSettings({ ...DEFAULT_SETTINGS });
    await wait(500);
    log(`restored: bg=${getComputedStyle(state.readerEl).backgroundColor} size=${state.fontSize} line=${getComputedStyle(state.flowEl).lineHeight}`);
    closeSettings();
    log(`settings panel closed: hidden=${settingsEl.classList.contains('hidden')}`);
  } catch (err) {
    log(`ERROR ${String(err && err.stack ? err.stack : err)}`);
  }
  log('DONE');
}

/* Moving the window between displays changes devicePixelRatio; recompute image
   boxes (crisp cap) and repaginate with the same anchor. */
function watchDevicePixelRatio() {
  if (!window.matchMedia) return;
  const dpr = Math.max(1, window.devicePixelRatio || 1);
  const mq = window.matchMedia(`(resolution: ${dpr}dppx)`);
  const onChange = () => {
    if (state.currentSectionReady) {
      const anchor = captureAnchor(state.page) || { kind: 'start' };
      relayoutWithAnchor(anchor);
    }
    watchDevicePixelRatio();
  };
  if (mq.addEventListener) mq.addEventListener('change', onChange, { once: true });
}

// ---------------------------------------------------------------------------
// Math validation capture hooks (env-gated host capture mode; see app.rs)
// These drive the same real reader state/pagination/settings pipeline and
// return DOM measurements; they never bypass the reading UI.
// ---------------------------------------------------------------------------

function captureSleep(ms) {
  return new Promise((resolve) => window.setTimeout(resolve, ms));
}

function captureSettingsEqual(a, b) {
  if (!a || !b) return false;
  const keys = ['font', 'font_size_px', 'line_height', 'paragraph_gap_em', 'letter_spacing_em', 'background'];
  for (const key of keys) {
    const av = a[key];
    const bv = b[key];
    if (typeof bv === 'number') {
      if (!Number.isFinite(Number(av)) || Math.abs(Number(av) - bv) > 0.01) return false;
    } else if (av !== bv) {
      return false;
    }
  }
  return true;
}

async function capturePrepare(cfg) {
  const token = String((cfg && cfg.token) || '');
  const section = Number(cfg.section);
  window.__capture = { token, phase: 'preparing', error: null, readyAt: 0 };
  try {
    if (cfg.settings && typeof cfg.settings === 'object' && !captureSettingsEqual(state.settings, cfg.settings)) {
      queueSettings(cfg.settings);
      // Let the settings debounce + host theme_changed + layout settle finish.
      await captureSleep(160);
      await captureSleep(380);
    }
    if (window.__capture.token !== token) return;
    loadSection(section, { kind: 'start' });
    const deadline = performance.now() + 10000;
    let settled = false;
    while (performance.now() < deadline) {
      await captureSleep(80);
      if (window.__capture.token !== token) return;
      if (state.section === section && state.currentSectionReady && !state.loadingSection
          && !state.resizePending && !state.layoutChangePending
          && document.fonts.status === 'loaded' && state.inflightImages.size === 0) {
        settled = true;
        break;
      }
    }
    if (!settled) {
      throw new Error(`capture prepare timeout section=${section} state.section=${state.section} ready=${state.currentSectionReady} loading=${state.loadingSection} font=${document.fonts.status} images=${state.inflightImages.size}`);
    }
    await captureSleep(320);
    if (window.__capture.token !== token) return;
    // Hide the transient page-number toast so captures are deterministic.
    indicator.classList.remove('is-visible');
    window.clearTimeout(state.indicatorTimer);
    window.__capture.phase = 'ready';
    window.__capture.readyAt = performance.now();
  } catch (err) {
    if (window.__capture.token === token) {
      window.__capture.phase = 'error';
      window.__capture.error = String(err && err.stack ? err.stack : err);
    }
  }
}

function captureState() {
  const c = window.__capture || {};
  return {
    token: c.token || null,
    phase: c.phase || 'idle',
    error: c.error || null,
    readyAt: c.readyAt || 0,
    innerWidth: window.innerWidth,
    innerHeight: window.innerHeight,
    dpr: window.devicePixelRatio || 1,
    bookId: state.bookId,
    generation: state.generation,
    sectionCount: state.sectionCount,
    section: state.section,
    pages: state.pages,
    page: state.page,
    currentSectionReady: state.currentSectionReady,
    loadingSection: state.loadingSection,
    resizePending: state.resizePending,
    layoutChangePending: state.layoutChangePending,
    inflightImages: state.inflightImages.size,
    fontsStatus: document.fonts ? document.fonts.status : 'unavailable',
    settings: state.settings,
  };
}

function captureGotoPage(page) {
  if (!state.currentSectionReady) return false;
  const target = Math.max(0, Math.min(state.pages - 1, Number(page) || 0));
  scrollToPage(target, { showIndicator: false, snapToContent: false });
  void state.pageEl.offsetWidth;
  return state.page === target;
}

const captureGlyphCache = new Map();

function captureGlyphProbe(chars, fontFamily) {
  const key = String(fontFamily || '');
  if (captureGlyphCache.has(key)) return { ...captureGlyphCache.get(key), cached: true };
  const canvas = document.createElement('canvas');
  canvas.width = 72;
  canvas.height = 72;
  const ctx = canvas.getContext('2d', { willReadFrequently: true });
  const draw = (ch) => {
    ctx.clearRect(0, 0, 72, 72);
    ctx.font = `48px ${key}`;
    ctx.textBaseline = 'top';
    ctx.fillStyle = '#000';
    ctx.fillText(ch, 4, 4);
    return ctx.getImageData(0, 0, 72, 72).data;
  };
  const same = (a, b) => {
    let diff = 0;
    for (let i = 0; i < a.length; i += 4) {
      if (Math.abs(a[i] - b[i]) > 24 || Math.abs(a[i + 1] - b[i + 1]) > 24
          || Math.abs(a[i + 2] - b[i + 2]) > 24 || Math.abs(a[i + 3] - b[i + 3]) > 24) {
        diff += 1;
        if (diff > 6) return false;
      }
    }
    return true;
  };
  const tofuA = draw('\uFFFD');
  const tofuB = draw('\uFFFE');
  const missing = [];
  for (const ch of chars) {
    const glyph = draw(ch);
    if (same(glyph, tofuA) || same(glyph, tofuB)) missing.push(ch);
  }
  const result = { fontFamily: key, total: chars.length, missing };
  captureGlyphCache.set(key, result);
  return { ...result, cached: false };
}

function captureCollectMetrics() {
  const flow = state.flowEl;
  const pageEl = state.pageEl;
  const sheet = state.sheetEl;
  if (!flow || !pageEl) throw new Error('reader not ready');
  const pr = pageEl.getBoundingClientRect();
  const sr = sheet ? sheet.getBoundingClientRect() : null;
  const flowStyle = getComputedStyle(flow);
  const contentW = state.contentWidth;
  const contentH = state.contentHeight;
  const step = state.step || 1;
  const nodes = Array.from(flow.querySelectorAll('math'));
  const math = nodes.map((m, index) => {
    const r = m.getBoundingClientRect();
    const cs = getComputedStyle(m);
    const col = Math.floor((r.left + pageEl.scrollLeft - pr.left + 0.5) / step);
    const localLeft = r.left - pr.left + (state.page - col) * step;
    const localTop = r.top - pr.top;
    const localRight = localLeft + r.width;
    const localBottom = localTop + r.height;
    const overLeft = localLeft < -0.5;
    const overRight = localRight > contentW + 0.5;
    const overTop = localTop < -0.5;
    const overBottom = localBottom > contentH + 0.5;
    const inlineSize = m.style.fontSize || null;
    const baseFont = state.effectiveFontSize || state.fontSize || 20;
    const scaled = inlineSize ? parseFloat(inlineSize) / baseFont : 1;
    const hiddenInClosedDetails = Boolean(m.closest && m.closest('details:not([open])'));
    return {
      index,
      id: m.id || null,
      display: m.getAttribute('display') || 'inline',
      column: col,
      page: Math.max(0, Math.min(state.pages - 1, col)),
      localLeft: +localLeft.toFixed(2),
      localTop: +localTop.toFixed(2),
      width: +r.width.toFixed(2),
      height: +r.height.toFixed(2),
      localRight: +localRight.toFixed(2),
      localBottom: +localBottom.toFixed(2),
      fontSize: cs.fontSize,
      inlineFontSize: inlineSize,
      scale: +Number.isFinite(scaled) ? +scaled.toFixed(4) : 1,
      fontFamily: cs.fontFamily,
      color: cs.color,
      scrollWidth: m.scrollWidth,
      scrollHeight: m.scrollHeight,
      overLeft, overRight, overTop, overBottom,
      hiddenInClosedDetails,
      scaledToFloor: inlineSize !== null && scaled <= 0.251,
      text: (m.textContent || '').replace(/\s+/g, ' ').trim().slice(0, 240),
    };
  });
  const overlaps = [];
  for (let i = 0; i < math.length; i++) {
    for (let j = i + 1; j < math.length; j++) {
      const a = math[i];
      const b = math[j];
      if (a.hiddenInClosedDetails || b.hiddenInClosedDetails) continue;
      if (a.page !== b.page) continue;
      const ox = Math.min(a.localRight, b.localRight) - Math.max(a.localLeft, b.localLeft);
      const oy = Math.min(a.localBottom, b.localBottom) - Math.max(a.localTop, b.localTop);
      if (ox > 1.0 && oy > 1.0) {
        overlaps.push({ a: a.id || a.index, b: b.id || b.index, page: a.page, overlapX: +ox.toFixed(2), overlapY: +oy.toFixed(2) });
      }
    }
  }
  const clipping = math.filter((m) => !m.hiddenInClosedDetails && (m.overLeft || m.overRight || m.overTop || m.overBottom))
    .map((m) => ({ id: m.id || m.index, page: m.page, overLeft: m.overLeft, overRight: m.overRight, overTop: m.overTop, overBottom: m.overBottom, width: m.width, localLeft: m.localLeft, localRight: m.localRight, height: m.height, localTop: m.localTop, localBottom: m.localBottom, scaledToFloor: m.scaledToFloor }));
  const pagesWithMath = Array.from(new Set(math.map((m) => m.page))).sort((a, b) => a - b);
  const chars = Array.from(new Set(Array.from(nodes.map((m) => m.textContent || '').join('')).filter((ch) => !/\s/.test(ch))));
  const mathFontFamily = nodes.length ? getComputedStyle(nodes[0]).fontFamily : flowStyle.fontFamily;
  const glyphs = captureGlyphProbe(chars, mathFontFamily);
  const images = Array.from(flow.querySelectorAll('img')).map((img, index) => {
    const r = img.getBoundingClientRect();
    const col = Math.floor((r.left + pageEl.scrollLeft - pr.left + 0.5) / step);
    const localLeft = r.left - pr.left + (state.page - col) * step;
    const localTop = r.top - pr.top;
    return {
      index,
      alt: img.getAttribute('alt') || '',
      resource: img.getAttribute('data-uly-res') || null,
      src: img.getAttribute('src') || null,
      complete: img.complete,
      naturalWidth: img.naturalWidth,
      naturalHeight: img.naturalHeight,
      column: col,
      page: Math.max(0, Math.min(state.pages - 1, col)),
      localLeft: +localLeft.toFixed(2),
      localTop: +localTop.toFixed(2),
      width: +r.width.toFixed(2),
      height: +r.height.toFixed(2),
      loadedClass: img.classList.contains('ul-img-loaded'),
      failedClass: img.classList.contains('ul-img-failed'),
    };
  });
  const pagesWithImages = Array.from(new Set(images.map((im) => im.page))).sort((a, b) => a - b);
  return {
    collectedAt: new Date().toISOString(),
    documentVisibility: { hidden: document.hidden, state: document.visibilityState, hasFocus: document.hasFocus() },
    viewport: { innerWidth: window.innerWidth, innerHeight: window.innerHeight, dpr: window.devicePixelRatio || 1 },
    state: captureState(),
    page: {
      sheet: sr ? { left: +sr.left.toFixed(2), top: sr.top === undefined ? null : +sr.top.toFixed(2), width: +sr.width.toFixed(2), height: +sr.height.toFixed(2) } : null,
      content: { left: +pr.left.toFixed(2), top: +pr.top.toFixed(2), width: contentW, height: contentH },
      pages: state.pages,
      page: state.page,
      step: state.step,
      gap: state.gap,
      effectiveFontSize: state.effectiveFontSize,
      columnWidth: contentW,
      columnHeight: contentH,
    },
    settings: state.settings,
    fonts: document.fonts ? Array.from(document.fonts).map((f) => ({ family: f.family, status: f.status, weight: f.weight, style: f.style })) : [],
    computedStyles: {
      flowFontFamily: flowStyle.fontFamily,
      flowFontSize: flowStyle.fontSize,
      flowLineHeight: flowStyle.lineHeight,
      mathFontFamily,
    },
    mathCount: math.length,
    math,
    overlaps,
    clipping,
    pagesWithMath,
    pagesWithImages,
    glyphProbe: glyphs,
    images,
  };
}

// Exposed for the developer self-test driven by ULY_DEBUG_DRIVE (trusted app JS world only).
window.__ulyDev = {
  runSelfTest: runDebugSelfTest,
  capturePrepare,
  captureState,
  captureGoToPage: captureGotoPage,
  captureCollectMetrics,
};

(function boot() {
  ensureShadow();
  if (state.flowEl) state.flowEl.addEventListener('click', onFlowClick);
  renderLibrary();
  watchDevicePixelRatio();
  send({ type: 'debug_log', message: 'main.js booted' });
  send({ type: 'ready' });
})();
