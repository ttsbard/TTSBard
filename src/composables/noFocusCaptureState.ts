let active = false

export function setNoFocusCaptureActive(value: boolean): void {
  active = value
}

export function isNoFocusCaptureActive(): boolean {
  return active
}
