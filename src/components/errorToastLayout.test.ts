import { describe, it, expect } from 'vitest'
import { fitToastWidth, mergeLineRects, type ToastLineMeasure, type ToastMeasureAt } from './errorToastLayout'

interface MeasureScript {
  /** messageBoxWidth -> line widths at that toast width */
  byWidth: Record<number, number[]>
  messageBoxWidth: number
  calls: number[]
}

function scriptedMeasure(script: MeasureScript): ToastMeasureAt {
  return (width: number) => {
    script.calls.push(width)
    const lines = script.byWidth[width]
    if (!lines) return null
    const measure: ToastLineMeasure = {
      messageBoxWidth: script.messageBoxWidth,
      lineWidths: lines,
    }
    return measure
  }
}

// Chrome at the 480px cap: icon 16 + gaps 8+8 + close 20 + padding 24 = 76,
// so the message box is 404 wide when the toast is at its cap.
const CAP = 480
const CHROME = 76

describe('fitToastWidth', () => {
  it('clamps a wrapped toast to the widest line plus chrome, rounded up', () => {
    const script: MeasureScript = {
      byWidth: { 480: [300, 250], 376: [300, 250] },
      messageBoxWidth: 404,
      calls: [],
    }
    expect(fitToastWidth(CAP, scriptedMeasure(script))).toBe(376)
    // Measured first at the full cap, then verified at the fitted width.
    expect(script.calls).toEqual([480, 376])
  })

  it('rounds fractional line widths up', () => {
    const script: MeasureScript = {
      byWidth: { 480: [300.25, 250], 377: [300.25, 250] },
      messageBoxWidth: 404,
      calls: [],
    }
    expect(fitToastWidth(CAP, scriptedMeasure(script))).toBe(377)
    expect(script.calls).toEqual([480, 377])
  })

  it('keeps the adaptive width for a single-line toast', () => {
    const script: MeasureScript = {
      byWidth: { 480: [120] },
      messageBoxWidth: 404,
      calls: [],
    }
    expect(fitToastWidth(CAP, scriptedMeasure(script))).toBeNull()
    // No verification re-measure happens after the single-line short-circuit.
    expect(script.calls).toEqual([480])
  })

  it('keeps the adaptive width when the widest line already reaches the cap', () => {
    const script: MeasureScript = {
      byWidth: { 480: [404, 96] },
      messageBoxWidth: 404,
      calls: [],
    }
    expect(fitToastWidth(CAP, scriptedMeasure(script))).toBeNull()
    // No verification re-measure happens after the cap short-circuit.
    expect(script.calls).toEqual([480])
  })

  it('keeps the adaptive width when narrowing would add a line', () => {
    const script: MeasureScript = {
      byWidth: { 480: [300, 250], 376: [280, 240, 30] },
      messageBoxWidth: 404,
      calls: [],
    }
    expect(fitToastWidth(CAP, scriptedMeasure(script))).toBeNull()
  })

  it('keeps the adaptive width when the re-measure fails', () => {
    const script: MeasureScript = {
      byWidth: { 480: [300, 250] },
      messageBoxWidth: 404,
      calls: [],
    }
    expect(fitToastWidth(CAP, scriptedMeasure(script))).toBeNull()
  })

  it('keeps the adaptive width without a usable measurement', () => {
    expect(fitToastWidth(CAP, () => null)).toBeNull()
    expect(fitToastWidth(CAP, () => ({ messageBoxWidth: 0, lineWidths: [10] }))).toBeNull()
    expect(fitToastWidth(CAP, () => ({ messageBoxWidth: 404, lineWidths: [] }))).toBeNull()
    expect(fitToastWidth(CAP, () => ({ messageBoxWidth: 404, lineWidths: [0] }))).toBeNull()
  })

  it('keeps the adaptive width for a non-positive cap', () => {
    let called = false
    expect(fitToastWidth(0, () => {
      called = true
      return null
    })).toBeNull()
    expect(called).toBe(false)
  })

  it('supports the compact cap (field to field, no shared 480px maximum)', () => {
    const compactCap = 458
    const script: MeasureScript = {
      byWidth: { 458: [300, 250], 376: [300, 250] },
      messageBoxWidth: 458 - CHROME,
      calls: [],
    }
    expect(fitToastWidth(compactCap, scriptedMeasure(script))).toBe(376)
    expect(script.calls).toEqual([458, 376])
  })
})

// Client rects at (left..right) on a line at y = line * 20.
function rectAt(left: number, right: number, line: number) {
  return { left, right, top: line * 20, bottom: line * 20 + 19 }
}

describe('mergeLineRects', () => {
  it('merges fragmented rects of one visual line into its union width', () => {
    expect(mergeLineRects([rectAt(0, 150, 0), rectAt(140, 300, 0)])).toEqual([300])
  })

  it('keeps distinct visual lines separate and ordered by top', () => {
    expect(mergeLineRects([rectAt(0, 300, 1), rectAt(0, 250, 0)])).toEqual([250, 300])
  })

  it('drops empty rects and handles an empty input', () => {
    expect(mergeLineRects([])).toEqual([])
    expect(mergeLineRects([{ left: 10, right: 10, top: 0, bottom: 19 }])).toEqual([])
  })
})
