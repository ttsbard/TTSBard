import { beforeEach, describe, expect, it, vi } from 'vitest'
import type { Zonos3StatusDto } from './zonos3Types'
import {
  DELETE_ZONOS3_VOICE_COMMAND,
  IMPORT_ZONOS3_VOICE_COMMAND,
  PREVIEW_ZONOS3_VOICE_COMMAND,
  RENAME_ZONOS3_VOICE_COMMAND,
  SELECT_ZONOS3_BACKBONE_COMMAND,
  SELECT_ZONOS3_VOICE_COMMAND,
  ZONOS3_DELETE_MODEL_COMMAND,
  ZONOS3_LOAD_MODEL_COMMAND,
  ZONOS3_MODELS_CHANGED_EVENT,
  ZONOS3_RUNTIME_CHANGED_EVENT,
  ZONOS3_STATUS_COMMAND,
  ZONOS3_UNLOAD_MODEL_COMMAND,
  ZONOS3_VOICES_CHANGED_EVENT,
  deleteZonos3Model,
  deleteZonos3Voice,
  getZonos3Status,
  importZonos3Voice,
  loadZonos3Model,
  previewZonos3Voice,
  renameZonos3Voice,
  selectZonos3Backbone,
  selectZonos3Voice,
  unloadZonos3Model,
  zonos3VoiceById,
} from './zonos3'

const invokeMock = vi.hoisted(() => vi.fn())

vi.mock('@tauri-apps/api/core', () => ({
  invoke: invokeMock,
}))

function statusFixture(overrides: Partial<Zonos3StatusDto> = {}): Zonos3StatusDto {
  return {
    model: {
      package_id: 'zonos3-mini',
      provider_id: 'local-zonos3:zonos3-mini',
      display_name: 'ZONOS3-Mini',
      language: 'ru',
      install_state: 'installed',
      outdated: false,
      components: [],
      disk_bytes: 0,
      error_code: null,
    },
    runtime: { load_state: 'unloaded', active_request_id: null, error_code: null },
    voices: [
      {
        voice_id: 'zv_7ZZZZZZZZZZZZZZZZZZZZZZZZZ',
        display_name: 'Голос',
        duration_seconds: 1.5,
        available: true,
      },
    ],
    selected_voice_id: 'zv_7ZZZZZZZZZZZZZZZZZZZZZZZZZ',
    backbone: {
      options: [{ value: '', display_name: 'backbone-ptq', stock: true, size_bytes: 663150624 }],
      selected_value: null,
      available: true,
    },
    ...overrides,
  }
}

describe('zonos3 IPC client', () => {
  beforeEach(() => {
    invokeMock.mockReset()
  })

  it('uses the agreed command and event names', () => {
    expect(ZONOS3_STATUS_COMMAND).toBe('zonos3_status')
    expect(ZONOS3_LOAD_MODEL_COMMAND).toBe('zonos3_load_model')
    expect(ZONOS3_UNLOAD_MODEL_COMMAND).toBe('zonos3_unload_model')
    expect(ZONOS3_DELETE_MODEL_COMMAND).toBe('zonos3_delete_model')
    expect(IMPORT_ZONOS3_VOICE_COMMAND).toBe('import_zonos3_voice')
    expect(RENAME_ZONOS3_VOICE_COMMAND).toBe('rename_zonos3_voice')
    expect(DELETE_ZONOS3_VOICE_COMMAND).toBe('delete_zonos3_voice')
    expect(SELECT_ZONOS3_VOICE_COMMAND).toBe('select_zonos3_voice')
    expect(SELECT_ZONOS3_BACKBONE_COMMAND).toBe('select_zonos3_backbone')
    expect(PREVIEW_ZONOS3_VOICE_COMMAND).toBe('preview_zonos3_voice')
    expect(ZONOS3_MODELS_CHANGED_EVENT).toBe('zonos3-models-changed')
    expect(ZONOS3_RUNTIME_CHANGED_EVENT).toBe('zonos3-runtime-changed')
    expect(ZONOS3_VOICES_CHANGED_EVENT).toBe('zonos3-voices-changed')
  })

  it('returns the status snapshot as-is', async () => {
    const snapshot = statusFixture()
    invokeMock.mockResolvedValue(snapshot)
    await expect(getZonos3Status()).resolves.toEqual(snapshot)
    expect(invokeMock).toHaveBeenCalledWith('zonos3_status')
  })

  it('passes camelCase arguments the backend commands expect', async () => {
    invokeMock.mockResolvedValue(undefined)
    await loadZonos3Model('zonos3-mini')
    await unloadZonos3Model('zonos3-mini')
    await deleteZonos3Model('zonos3-mini')
    expect(invokeMock).toHaveBeenNthCalledWith(1, 'zonos3_load_model', {
      packageId: 'zonos3-mini',
    })
    expect(invokeMock).toHaveBeenNthCalledWith(2, 'zonos3_unload_model', {
      packageId: 'zonos3-mini',
    })
    expect(invokeMock).toHaveBeenNthCalledWith(3, 'zonos3_delete_model', {
      packageId: 'zonos3-mini',
    })

    invokeMock.mockResolvedValue(statusFixture())
    await importZonos3Voice('C:/voices/me.wav')
    await renameZonos3Voice('zv_7ZZZZZZZZZZZZZZZZZZZZZZZZZ', 'Новое имя')
    await deleteZonos3Voice('zv_7ZZZZZZZZZZZZZZZZZZZZZZZZZ')
    await selectZonos3Voice('zv_7ZZZZZZZZZZZZZZZZZZZZZZZZZ')
    expect(invokeMock).toHaveBeenNthCalledWith(4, 'import_zonos3_voice', {
      sourcePath: 'C:/voices/me.wav',
    })
    expect(invokeMock).toHaveBeenNthCalledWith(5, 'rename_zonos3_voice', {
      voiceId: 'zv_7ZZZZZZZZZZZZZZZZZZZZZZZZZ',
      displayName: 'Новое имя',
    })
    expect(invokeMock).toHaveBeenNthCalledWith(6, 'delete_zonos3_voice', {
      voiceId: 'zv_7ZZZZZZZZZZZZZZZZZZZZZZZZZ',
    })
    expect(invokeMock).toHaveBeenNthCalledWith(7, 'select_zonos3_voice', {
      voiceId: 'zv_7ZZZZZZZZZZZZZZZZZZZZZZZZZ',
    })

    // The main-model selection passes the raw value: empty for the stock
    // backbone, a kit file name, or an absolute external path.
    await selectZonos3Backbone('')
    await selectZonos3Backbone('alt.gguf')
    await selectZonos3Backbone('D:/models/big-l.gguf')
    expect(invokeMock).toHaveBeenNthCalledWith(8, 'select_zonos3_backbone', { value: '' })
    expect(invokeMock).toHaveBeenNthCalledWith(9, 'select_zonos3_backbone', { value: 'alt.gguf' })
    expect(invokeMock).toHaveBeenNthCalledWith(10, 'select_zonos3_backbone', {
      value: 'D:/models/big-l.gguf',
    })
  })

  it('keeps the preview argument shape aligned with preview_audio_file', async () => {
    invokeMock.mockResolvedValue(undefined)
    await previewZonos3Voice('zv_7ZZZZZZZZZZZZZZZZZZZZZZZZZ', {
      speakerDevice: 'Speakers',
      speakerVolume: 80,
    })
    expect(invokeMock).toHaveBeenCalledWith('preview_zonos3_voice', {
      voiceId: 'zv_7ZZZZZZZZZZZZZZZZZZZZZZZZZ',
      speakerDevice: 'Speakers',
      speakerVolume: 80,
    })
  })

  it('normalizes rejected command errors', async () => {
    invokeMock.mockRejectedValue('broken')
    await expect(getZonos3Status()).rejects.toBeDefined()
    await expect(selectZonos3Voice('zv_7ZZZZZZZZZZZZZZZZZZZZZZZZZ')).rejects.toBeDefined()
    expect(invokeMock).toHaveBeenCalledTimes(2)
  })

  it('finds the selected voice and tolerates unknown ids', () => {
    const status = statusFixture()
    expect(zonos3VoiceById(status, 'zv_7ZZZZZZZZZZZZZZZZZZZZZZZZZ')).toEqual(status.voices[0])
    expect(zonos3VoiceById(status, 'zv_missing')).toBeNull()
    expect(zonos3VoiceById(status, null)).toBeNull()
  })
})
