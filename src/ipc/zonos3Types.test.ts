import { describe, expect, it } from 'vitest'
import {
  ZONOS3_ERROR_CODES,
  isKnownZonos3ErrorCode,
  isKnownZonos3RequestState,
  zonos3CanSynthesize,
  zonos3InstallStatusKind,
  zonos3InstallStatusLabelKey,
  zonos3LoadStatusLabelKey,
  zonos3RequestStateLabelKey,
  zonos3SelectedBackboneOption,
  zonos3SelectedVoice,
  type Zonos3RequestResultDto,
  type Zonos3RequestState,
  type Zonos3StatusDto,
} from './zonos3Types'

const VOICE_ID = 'zv_01JEXA7Q8Z3M5T'
const PROVIDER_ID = 'local-zonos3:zonos3-mini'

/** The contract §6 status snapshot example. */
const INSTALLED_STATUS: Zonos3StatusDto = {
  model: {
    package_id: 'zonos3-mini',
    provider_id: PROVIDER_ID,
    display_name: 'ZONOS3-Mini',
    language: 'ru',
    install_state: 'installed',
    outdated: false,
    components: [
      { group: 'backbone', version: 'base-r1', present: true },
      { group: 'shared', version: 'base-r1', present: true },
      { group: 'heads', version: 'heads-r1', present: true },
    ],
    disk_bytes: 3221225472,
    error_code: null,
  },
  runtime: { load_state: 'busy', active_request_id: 17, error_code: null },
  voices: [
    { voice_id: VOICE_ID, display_name: 'Мой голос', duration_seconds: 6.2, available: true },
  ],
  selected_voice_id: VOICE_ID,
  backbone: {
    options: [
      { value: '', display_name: 'backbone-ptq', stock: true, size_bytes: 663150624 },
    ],
    selected_value: null,
    available: true,
  },
}

/** No installed model, no voices: a valid public payload, not an error. */
const EMPTY_STATUS: Zonos3StatusDto = {
  model: {
    package_id: 'zonos3-mini',
    provider_id: PROVIDER_ID,
    display_name: 'ZONOS3-Mini',
    language: 'ru',
    install_state: 'missing',
    outdated: false,
    components: [],
    disk_bytes: 0,
    error_code: null,
  },
  runtime: { load_state: 'unloaded', active_request_id: null, error_code: null },
  voices: [],
  selected_voice_id: null,
  backbone: { options: [], selected_value: null, available: true },
}

describe('zonos3 error codes', () => {
  it('lists exactly the contract §5.1 codes in order', () => {
    expect([...ZONOS3_ERROR_CODES]).toEqual([
      'zonos3.model_not_installed',
      'zonos3.model_incomplete',
      'zonos3.load_failed',
      'zonos3.native_unavailable',
      'zonos3.download_failed',
      'zonos3.hash_mismatch',
      'zonos3.disk_full',
      'zonos3.cancelled',
      'zonos3.voice_missing',
      'zonos3.voice_invalid_wav',
      'zonos3.voice_not_found',
      'zonos3.voice_persistence_failed',
      'zonos3.generation_failed',
      'zonos3.runtime_failed',
      'zonos3.text_invalid',
      'zonos3.busy',
      'zonos3.stale_request',
      'zonos3.unsupported',
    ])
  })

  it('recognizes known codes and rejects foreign and empty ones', () => {
    expect(isKnownZonos3ErrorCode('zonos3.model_not_installed')).toBe(true)
    expect(isKnownZonos3ErrorCode('zonos3.unsupported')).toBe(true)
    expect(isKnownZonos3ErrorCode('zonos3.status.unknown')).toBe(false)
    expect(isKnownZonos3ErrorCode('speech.queue_full')).toBe(false)
    expect(isKnownZonos3ErrorCode('')).toBe(false)
  })
})

describe('zonos3 status snapshot helpers', () => {
  it('exposes the §6 field names on the example payload', () => {
    expect(Object.keys(INSTALLED_STATUS.model).sort()).toEqual(
      [
        'package_id',
        'provider_id',
        'display_name',
        'language',
        'install_state',
        'outdated',
        'components',
        'disk_bytes',
        'error_code',
      ].sort(),
    )
    expect(Object.keys(INSTALLED_STATUS.runtime).sort()).toEqual(
      ['load_state', 'active_request_id', 'error_code'].sort(),
    )
    expect(Object.keys(INSTALLED_STATUS.voices[0]).sort()).toEqual(
      ['voice_id', 'display_name', 'duration_seconds', 'available'].sort(),
    )
    expect(Object.keys(INSTALLED_STATUS).sort()).toEqual(
      ['model', 'runtime', 'voices', 'selected_voice_id', 'backbone'].sort(),
    )
    expect(Object.keys(INSTALLED_STATUS.backbone).sort()).toEqual(
      ['options', 'selected_value', 'available'].sort(),
    )
    expect(Object.keys(INSTALLED_STATUS.backbone.options[0]).sort()).toEqual(
      ['value', 'display_name', 'stock', 'size_bytes'].sort(),
    )
    expect(INSTALLED_STATUS.voices[0].voice_id).toBe(VOICE_ID)
    expect(INSTALLED_STATUS.selected_voice_id).toBe(VOICE_ID)
  })

  it('labels install and load states by translation keys', () => {
    expect(zonos3InstallStatusLabelKey('installed')).toBe('tts.zonos3.install.installed')
    expect(zonos3InstallStatusLabelKey('installed_outdated')).toBe(
      'tts.zonos3.install.installed_outdated',
    )
    expect(zonos3LoadStatusLabelKey('busy')).toBe('tts.zonos3.load.busy')
    expect(zonos3LoadStatusLabelKey('load_failed')).toBe('tts.zonos3.load.load_failed')
    expect(zonos3InstallStatusKind('installed')).toBe('ready')
    expect(zonos3InstallStatusKind('installing')).toBe('warning')
    expect(zonos3InstallStatusKind('broken')).toBe('error')
  })

  it('works on the empty snapshot without an installed model', () => {
    expect(zonos3InstallStatusLabelKey('missing')).toBe('tts.zonos3.install.missing')
    expect(zonos3LoadStatusLabelKey('unloaded')).toBe('tts.zonos3.load.unloaded')
    expect(zonos3InstallStatusKind('missing')).toBe('error')
    expect(zonos3SelectedVoice(EMPTY_STATUS)).toBeNull()
    expect(zonos3CanSynthesize(EMPTY_STATUS)).toBe(false)
  })

  it('falls back to the unknown-status keys on out-of-contract values', () => {
    expect(zonos3InstallStatusLabelKey('gone' as Zonos3StatusDto['model']['install_state'])).toBe(
      'tts.zonos3.install.unknown',
    )
    expect(zonos3LoadStatusLabelKey('flying' as Zonos3StatusDto['runtime']['load_state'])).toBe(
      'tts.zonos3.load.unknown',
    )
    expect(zonos3InstallStatusKind('gone' as Zonos3StatusDto['model']['install_state'])).toBe(
      'error',
    )
  })
})

describe('zonos3 voice selection', () => {
  it('finds the selected voice by id', () => {
    expect(zonos3SelectedVoice(INSTALLED_STATUS)).toEqual(INSTALLED_STATUS.voices[0])
    expect(zonos3CanSynthesize(INSTALLED_STATUS)).toBe(true)
  })

  it('blocks synthesis when the selected voice is unavailable', () => {
    const brokenVoice: Zonos3StatusDto = {
      ...INSTALLED_STATUS,
      voices: [{ ...INSTALLED_STATUS.voices[0], available: false }],
    }
    expect(zonos3SelectedVoice(brokenVoice)).toEqual(brokenVoice.voices[0])
    expect(zonos3CanSynthesize(brokenVoice)).toBe(false)
  })

  it('blocks synthesis when the selection points to a deleted voice', () => {
    const staleSelection: Zonos3StatusDto = { ...INSTALLED_STATUS, voices: [] }
    expect(zonos3SelectedVoice(staleSelection)).toBeNull()
    expect(zonos3CanSynthesize(staleSelection)).toBe(false)
  })
})

describe('zonos3 backbone selection', () => {
  it('finds the selected main-model option and reports the stock default as null', () => {
    const kitModel: Zonos3StatusDto = {
      ...INSTALLED_STATUS,
      backbone: {
        options: [
          { value: '', display_name: 'backbone-ptq', stock: true, size_bytes: 663150624 },
          { value: 'alt.gguf', display_name: 'alt', stock: false, size_bytes: 4 },
        ],
        selected_value: 'alt.gguf',
        available: true,
      },
    }
    expect(zonos3SelectedBackboneOption(kitModel)?.value).toBe('alt.gguf')
    // Stock selection (null or empty persisted value) resolves to null.
    expect(zonos3SelectedBackboneOption(INSTALLED_STATUS)).toBeNull()
    const stockEmpty: Zonos3StatusDto = {
      ...INSTALLED_STATUS,
      backbone: { ...INSTALLED_STATUS.backbone, selected_value: '' },
    }
    expect(zonos3SelectedBackboneOption(stockEmpty)).toBeNull()
  })

  it('returns null when the selected main-model file has no option', () => {
    const gone: Zonos3StatusDto = {
      ...INSTALLED_STATUS,
      backbone: {
        options: [{ value: '', display_name: 'backbone-ptq', stock: true, size_bytes: 1 }],
        selected_value: 'gone.gguf',
        available: false,
      },
    }
    expect(zonos3SelectedBackboneOption(gone)).toBeNull()
  })
})

describe('zonos3 request results', () => {
  it('exposes the §6 result field names', () => {
    const completed: Zonos3RequestResultDto = {
      request_id: 17,
      state: 'completed',
      voice_id: VOICE_ID,
      sample_rate: 44100,
      channels: 1,
      duration_seconds: 4.81,
      seed: 42,
      error_code: null,
    }
    expect(Object.keys(completed).sort()).toEqual(
      [
        'request_id',
        'state',
        'voice_id',
        'sample_rate',
        'channels',
        'duration_seconds',
        'seed',
        'error_code',
      ].sort(),
    )
    expect(completed.sample_rate).toBe(44100)
    expect(completed.error_code).toBeNull()
    expect(zonos3RequestStateLabelKey(completed.state)).toBe('tts.zonos3.request.completed')
  })

  it('keeps error codes on cancelled, failed and stale results', () => {
    const results: Zonos3RequestResultDto[] = [
      {
        request_id: 18,
        state: 'cancelled',
        voice_id: VOICE_ID,
        seed: null,
        error_code: 'zonos3.cancelled',
      },
      {
        request_id: 19,
        state: 'failed',
        voice_id: VOICE_ID,
        seed: 42,
        error_code: 'zonos3.generation_failed',
      },
      {
        request_id: 12,
        state: 'stale',
        voice_id: VOICE_ID,
        seed: null,
        error_code: 'zonos3.stale_request',
      },
    ]
    for (const result of results) {
      expect(result.error_code).not.toBeNull()
      expect(result.sample_rate).toBeUndefined()
      expect(result.channels).toBeUndefined()
      expect(result.duration_seconds).toBeUndefined()
    }
    expect(zonos3RequestStateLabelKey('cancelled')).toBe('tts.zonos3.request.cancelled')
    expect(zonos3RequestStateLabelKey('failed')).toBe('tts.zonos3.request.failed')
    expect(zonos3RequestStateLabelKey('stale')).toBe('tts.zonos3.request.stale')
  })

  it('treats an unknown request state as the contract error key', () => {
    expect(isKnownZonos3RequestState('completed')).toBe(true)
    expect(isKnownZonos3RequestState('stale')).toBe(true)
    expect(isKnownZonos3RequestState('generating')).toBe(false)
    expect(isKnownZonos3RequestState('')).toBe(false)
    expect(zonos3RequestStateLabelKey('generating' as Zonos3RequestState)).toBe(
      'tts.zonos3.status.unknown',
    )
  })
})
