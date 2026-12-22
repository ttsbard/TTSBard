export type CaptureStatus = 'off' | 'arming' | 'active' | 'stopping' | 'error'

export interface CaptureRequestPayload {
  session_id: number
  target_hwnd: number
  layout_id: number
  layout_name: string
}

export interface CaptureEndedPayload {
  session_id: number
  reason: string
  recoverable: boolean
}

export interface CaptureKeyPayload {
  session_id: number
  seq: number
  kind: 'text' | 'command' | 'layout'
  text?: string | null
  command?: string | null
  repeat: boolean
  shift: boolean
  ctrl: boolean
  alt: boolean
  layout_id: number
  layout_name: string
}

export interface CaptureStateDto {
  active: boolean
  session_id: number | null
  phase: string | null
  target_hwnd: number | null
  layout_name: string | null
  last_reason: string | null
}

export type CaptureEditorAction = 'none' | 'submit' | 'submit_continue' | 'cancel'

export interface CaptureEditorResult {
  action: CaptureEditorAction
}
