/**
 * Width fitting for the global error toasts.
 *
 * A toast is a flex item with a max-width cap; a wrapped message therefore
 * stretches the toast to the whole available width even when the last line
 * of text is short. The fitting logic measures the same message at that
 * full available width, finds the actual line boxes and clamps the toast to
 * the widest line plus the fixed chrome around the message (icon, close
 * button, gaps and the surface padding). Narrowing never adds a line: the
 * result is re-measured and discarded when the re-wrap does not reproduce
 * the original line count. Every caller re-runs this from the ORIGINAL
 * available width, so a wider window lets the toast grow again.
 */

/** The shared `.ui-notice` maximum in px (min(480px, 100%)). */
export const TOAST_MAX_WIDTH = 480

export interface ToastLineMeasure {
  /** Width of the message box at the measured toast width. */
  messageBoxWidth: number
  /** Widths of the wrapped text line boxes at that width. */
  lineWidths: number[]
}

/** Measures the message wrapped at the given toast width; null when unavailable. */
export type ToastMeasureAt = (width: number) => ToastLineMeasure | null

interface LineRectLike {
  left: number
  right: number
  top: number
  bottom: number
}

/**
 * Collapses the client rects of one wrapped text into per-visual-line widths.
 * A browser may emit several rects for a single line (fragmented inline
 * boxes), so rects whose vertical extents overlap are merged and each line is
 * measured as the union of its side boundaries.
 */
export function mergeLineRects(rects: readonly LineRectLike[]): number[] {
  const sorted = [...rects]
    .filter((rect) => rect.right > rect.left)
    .sort((a, b) => a.top - b.top || a.left - b.left)
  const lineWidths: number[] = []
  let line: { left: number; right: number; bottom: number } | null = null
  for (const rect of sorted) {
    if (line !== null && rect.top < line.bottom) {
      line.left = Math.min(line.left, rect.left)
      line.right = Math.max(line.right, rect.right)
      line.bottom = Math.max(line.bottom, rect.bottom)
      continue
    }
    if (line !== null) lineWidths.push(line.right - line.left)
    line = { left: rect.left, right: rect.right, bottom: rect.bottom }
  }
  if (line !== null) lineWidths.push(line.right - line.left)
  return lineWidths
}

/**
 * Fitted toast width for the given cap (the mode's effective maximum), or
 * null when the toast should keep its adaptive width: no measurement, an
 * empty message, no gain against the cap, or a re-wrap that would add a
 * line.
 */
export function fitToastWidth(
  maxToastWidth: number,
  measureAt: ToastMeasureAt,
): number | null {
  if (!(maxToastWidth > 0)) return null
  const full = measureAt(maxToastWidth)
  if (!full || !(full.messageBoxWidth > 0) || full.lineWidths.length === 0) return null
  // A single-line toast keeps its adaptive width: shrink-to-fit already
  // matches its only line.
  if (full.lineWidths.length < 2) return null
  const chrome = maxToastWidth - full.messageBoxWidth
  if (!(chrome >= 0)) return null
  const widestLine = Math.max(...full.lineWidths)
  if (!(widestLine > 0)) return null
  const fitted = Math.ceil(widestLine + chrome)
  // The available width (or the shared maximum) is already tight.
  if (!(fitted < maxToastWidth)) return null
  const refit = measureAt(fitted)
  if (!refit || refit.lineWidths.length > full.lineWidths.length) return null
  return fitted
}
