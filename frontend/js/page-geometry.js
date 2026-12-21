/* UlyReader single-page geometry.
   Pure functions: given the Rust ReadingTheme.page spec, the user's base font
   size, and the viewport in CSS px, derive one centered portrait page that
   preserves its aspect ratio and never overflows the window.

   The page is a scaled book sheet: margins are ratios of the page box, and
   typography scales with page width around PageSpec.reference_width_px so the
   line measure stays balanced as the page grows or shrinks. */

export const DEFAULT_ASPECT_RATIO = 210 / 148; // A5 portrait, height / width ≈ 1.419
export const B5_ASPECT_RATIO = 250 / 176; // B5-like alternative for larger layouts

// Focus mode trims the top/bottom paper margin so the full-display sheet is
// mostly content, then re-invests the reclaimed height in slightly larger type
// (bounded so custom PageSpec ratios stay sane) to keep the line count close.
const FOCUS_INNER_Y_RATIO = 0.04;
const FOCUS_MAX_TYPE_BOOST = 1.12;

function positive(value, fallback) {
  return Number.isFinite(value) && value > 0 ? value : fallback;
}

function nonNegative(value, fallback) {
  return Number.isFinite(value) && value >= 0 ? value : fallback;
}

function clamp(value, lo, hi) {
  return Math.max(lo, Math.min(hi, value));
}

export function computePageMetrics(theme, baseFontSize, viewportWidth, viewportHeight, pageOverride = null, devicePixelRatio = 1, options = null) {
  const p = (theme && theme.page) || {};
  const baseFont = positive(baseFontSize, 20);
  const vw = positive(viewportWidth, 1);
  const vh = positive(viewportHeight, 1);
  const dpr = Math.max(1, positive(devicePixelRatio, 1));
  // Snap layout values to the device-pixel grid so the page sheet, inner
  // column box, and pagination scroll offsets land on whole backing pixels
  // (crucial on 2x Retina displays to avoid fractional-pixel blur).
  const snap = (value) => Math.round(value * dpr) / dpr;

  // Portrait height/width ratio; custom themes may override via PageSpec.aspect_ratio.
  // Fixed-layout sources (PDF pages) supply their own page proportion so the
  // visible paper sheet matches the source page exactly.
  const overrideAspect = pageOverride ? positive(pageOverride.aspectRatio, NaN) : NaN;
  const aspect = Number.isFinite(overrideAspect)
    ? clamp(overrideAspect, 0.05, 20.0)
    : clamp(positive(p.aspect_ratio, DEFAULT_ASPECT_RATIO), 0.5, 3.0);

  // Surrounding breathing room: the mat around the paper sheet (room for the page's edge shadows).
  // Focus mode removes the mat so the sheet reaches the top and bottom edges
  // of the display (height-limited portrait pages span the full viewport height).
  const padRatio = nonNegative(p.viewport_padding_ratio, 0.025);
  const padMin = nonNegative(p.viewport_padding_min_px, 12);
  const edgeToEdge = Boolean(options && options.edgeToEdge);
  const outerPad = edgeToEdge
    ? 0
    : snap(Math.min(Math.max(padMin, padRatio * Math.min(vw, vh)), Math.min(vw, vh) * 0.25));

  const availW = Math.max(0, vw - 2 * outerPad);
  const availH = Math.max(0, vh - 2 * outerPad);

  // Fit the aspect-locked page inside the available box, then center it.
  let pageW = Math.min(availW, availH / aspect);
  let pageH = pageW * aspect;
  if (pageH > availH) {
    pageH = availH;
    pageW = pageH / aspect;
  }
  pageW = Math.max(0, Math.min(availW, snap(pageW)));
  pageH = Math.max(0, Math.min(availH, snap(pageW * aspect)));
  const x = snap((vw - pageW) / 2);
  const y = snap((vh - pageH) / 2);

  // Inner book margins scale with the page sheet. A fixed page (PDF) fills the
  // whole sheet edge-to-edge, so it has no reader inner margins of its own.
  const fullBleed = Boolean(pageOverride && pageOverride.fullBleed);
  const innerXRatio = fullBleed ? 0 : clamp(nonNegative(p.page_padding_x_ratio, 0.085), 0, 0.35);
  const baseInnerYRatio = fullBleed ? 0 : clamp(nonNegative(p.page_padding_y_ratio, 0.075), 0, 0.35);
  const innerYRatio = fullBleed
    ? 0
    : (edgeToEdge ? Math.min(baseInnerYRatio, FOCUS_INNER_Y_RATIO) : baseInnerYRatio);
  const padX = snap(pageW * innerXRatio);
  const basePadY = snap(pageH * baseInnerYRatio);
  const padY = snap(pageH * innerYRatio);
  const contentW = Math.max(0, pageW - 2 * padX);
  const contentH = Math.max(0, pageH - 2 * padY);

  // Typography scales proportionally with page width, clamped for tiny/huge displays.
  const refW = positive(p.reference_width_px, 800);
  const minScale = positive(p.min_type_scale, 0.75);
  const maxScale = Math.max(minScale, positive(p.max_type_scale, 1.6));
  const rawScale = pageW / refW;
  const minFont = positive(p.min_font_px, 13);
  // Focus mode's reclaimed vertical space buys slightly larger glyphs so the
  // page keeps roughly the same lines per page instead of just adding lines.
  const focusBoost = edgeToEdge && !fullBleed
    ? clamp(contentH / Math.max(1, pageH - 2 * basePadY), 1, FOCUS_MAX_TYPE_BOOST)
    : 1;
  // Quantize the effective font size to the device-pixel grid so glyph origin
  // and advances are not repeatedly rounded to fractional CSS pixels.
  const fontSize = Math.max(snap(minFont), snap(baseFont * clamp(rawScale * focusBoost, minScale, maxScale)));
  const typeScale = fontSize / baseFont;

  const gap = snap(nonNegative(p.column_gap_em, 2.0) * fontSize);
  const step = contentW + gap;

  return {
    viewportW: vw,
    viewportH: vh,
    dpr,
    outerPad,
    aspectRatio: aspect,
    fullBleed,
    pageW,
    pageH,
    // Page sheet box (centered in the viewport, never overflowing).
    x,
    y,
    // Inner text area (multicol clipped scroller) inside the page sheet.
    padX,
    padY,
    contentX: x + padX,
    contentY: y + padY,
    contentW,
    contentH,
    // Typography scale and pagination step.
    typeScale,
    fontSize,
    gap,
    step,
  };
}
