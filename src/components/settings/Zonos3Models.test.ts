// @vitest-environment jsdom
import { beforeAll, afterEach, describe, expect, it, vi } from 'vitest'
import { createApp, nextTick } from 'vue'
import { i18n } from '../../i18n'
import {
  MODEL_DOWNLOADS_CANCEL_COMMAND,
  MODEL_DOWNLOADS_INSTALL_COMMAND,
  MODEL_DOWNLOADS_STATUS_COMMAND,
  useModelDownloads,
} from '../../composables/useModelDownloads'
import Zonos3Models, {
  ZONOS3_DELETE_COMMAND,
  ZONOS3_LOAD_COMMAND,
  ZONOS3_MODELS_CHANGED_EVENT,
  ZONOS3_RUNTIME_CHANGED_EVENT,
  ZONOS3_STATUS_COMMAND,
  ZONOS3_UNLOAD_COMMAND,
} from './Zonos3Models.vue'

const { invokeMock, confirmMock, listenMock, eventListeners } = vi.hoisted(() => ({
  invokeMock: vi.fn(),
  confirmMock: vi.fn(),
  listenMock: vi.fn(),
  eventListeners: new Map<string, (event: { payload: unknown }) => void>(),
}))

vi.mock('@tauri-apps/api/core', () => ({
  invoke: invokeMock,
}))

vi.mock('@tauri-apps/api/event', () => ({
  listen: listenMock,
}))

vi.mock('@tauri-apps/plugin-dialog', () => ({
  confirm: confirmMock,
}))

listenMock.mockImplementation(async (event: string, handler: (event: { payload: unknown }) => void) => {
  eventListeners.set(event, handler)
  return () => {
    eventListeners.delete(event)
  }
})

/**
 * The `tts.zonos3.*` keys do not exist in the locale catalogs yet (task 007
 * only prepares them in its report; 015 adds them). The test registers the
 * proposed English strings so assertions check rendered text, not raw keys.
 */
const TEST_MESSAGES: Record<string, string> = {
  'tts.zonos3.settings.title': 'ZONOS3 (voice cloning)',
  'tts.zonos3.settings.desc':
    'Local voice cloning model. Windows x64 · CPU · Russian language. Synthesis runs on this computer.',
  'tts.zonos3.settings.loading': 'Loading ZONOS3 status…',
  'tts.zonos3.settings.refresh': 'Refresh ZONOS3 status',
  'tts.zonos3.settings.error.load': 'Could not load the ZONOS3 status.',
  'tts.zonos3.settings.message.refreshed': 'ZONOS3 status refreshed.',
  'tts.zonos3.settings.disk_size': 'On disk: {size}',
  'tts.zonos3.settings.components': 'Kit: {present} of {total}',
  'tts.zonos3.settings.components_missing': 'Missing: {groups}',
  'tts.zonos3.settings.broken_hint':
    'The kit is damaged — mandatory files are missing or fail verification.',
  'tts.zonos3.settings.load_prefix': 'In memory:',
  'tts.zonos3.settings.action.load_memory': 'Load into memory',
  'tts.zonos3.settings.action.retry_load_memory': 'Retry loading',
  'tts.zonos3.settings.action.unload_memory': 'Unload from memory',
  'tts.zonos3.settings.action.delete': 'Delete from disk',
  'tts.zonos3.settings.delete_title': 'Delete model',
  'tts.zonos3.settings.delete_confirm': 'Delete "{name}" from disk?',
  'tts.zonos3.settings.error.load_memory': 'Could not load the model into memory.',
  'tts.zonos3.settings.error.unload_memory': 'Could not unload the model from memory.',
  'tts.zonos3.settings.error.delete': 'Could not delete the model.',
  'tts.zonos3.settings.message.deleted': 'Model deleted.',
  'tts.zonos3.install.missing': 'Not installed',
  'tts.zonos3.install.installing': 'Downloading',
  'tts.zonos3.install.installed': 'Installed',
  'tts.zonos3.install.installed_outdated': 'Update available',
  'tts.zonos3.install.broken': 'Broken',
  'tts.zonos3.load.unloaded': 'Not loaded',
  'tts.zonos3.load.loading': 'Loading',
  'tts.zonos3.load.loaded': 'Loaded',
  'tts.zonos3.load.busy': 'Busy',
  'tts.zonos3.load.unloading': 'Unloading',
  'tts.zonos3.load.load_failed': 'Load failed',
}

beforeAll(() => {
  i18n.global.mergeLocaleMessage('en', TEST_MESSAGES)
})

const PROVIDER_ID = 'local-zonos3:zonos3-mini'
const PACKAGE_ID = 'zonos3-mini'

interface StatusOverrides {
  install_state?: string
  outdated?: boolean
  components?: unknown[]
  disk_bytes?: number
  error_code?: string | null
  load_state?: string
  active_request_id?: number | null
  runtime_error_code?: string | null
}

function buildStatusPayload(overrides: StatusOverrides = {}) {
  return {
    model: {
      package_id: PACKAGE_ID,
      provider_id: PROVIDER_ID,
      display_name: 'ZONOS3-Mini',
      language: 'ru',
      install_state: overrides.install_state ?? 'missing',
      outdated: overrides.outdated ?? false,
      components: overrides.components ?? [],
      disk_bytes: overrides.disk_bytes ?? 0,
      error_code: overrides.error_code ?? null,
    },
    runtime: {
      load_state: overrides.load_state ?? 'unloaded',
      active_request_id: overrides.active_request_id ?? null,
      error_code: overrides.runtime_error_code ?? null,
    },
    voices: [],
    selected_voice_id: null,
    backbone: {
      options: [{ value: '', display_name: 'backbone-ptq', stock: true, size_bytes: 663150624 }],
      selected_value: null,
      available: true,
    },
  }
}

const INSTALLED_COMPONENTS = [
  { group: 'backbone', version: 'base-r1', present: true },
  { group: 'shared', version: 'base-r1', present: true },
  { group: 'heads', version: 'heads-r1', present: true },
]

function buildModelDownloadsPayload() {
  return {
    catalog: null,
    catalog_download: null,
    metadata: { schema_version: 1, catalog_source_url: null, installed: [] },
    installed_package_ids: [],
    outdated_package_ids: [],
  }
}

function deferred<T>() {
  let resolve!: (value: T) => void
  let reject!: (reason?: unknown) => void
  const promise = new Promise<T>((res, rej) => {
    resolve = res
    reject = rej
  })
  return { promise, resolve, reject }
}

async function flushAsync() {
  for (let i = 0; i < 10; i++) {
    await Promise.resolve()
    await nextTick()
  }
}

function emitEvent(event: string, payload: unknown): void {
  const handler = eventListeners.get(event)
  if (!handler) throw new Error(`No listener registered for ${event}`)
  handler({ payload })
}

function findButton(root: HTMLElement, text: string): HTMLButtonElement | null {
  return (
    Array.from(root.querySelectorAll('button')).find((button) =>
      button.textContent?.includes(text),
    ) ?? null
  )
}

describe('Zonos3Models', () => {
  let host: HTMLDivElement | null = null
  let app: ReturnType<typeof createApp> | null = null

  afterEach(() => {
    app?.unmount()
    app = null
    host?.remove()
    host = null
    eventListeners.clear()
    vi.clearAllMocks()
  })

  /**
   * `zonos3Payload` is a mutable holder modelling the backend: the tests
   * change it before resolving commands or emitting events, mirroring how
   * the real service keeps the snapshot consistent with its own events.
   */
  async function mountSection(initialPayload: unknown = buildStatusPayload()) {
    let zonos3Payload = initialPayload
    const statusRequests: string[] = []
    const installDeferred = deferred<unknown>()
    const cancelDeferred = deferred<unknown>()
    const loadDeferred = deferred<unknown>()
    const deleteDeferred = deferred<unknown>()

    invokeMock.mockImplementation(async (command: string, args?: Record<string, unknown>) => {
      if (command === ZONOS3_STATUS_COMMAND) {
        statusRequests.push(command)
        return zonos3Payload
      }
      if (command === MODEL_DOWNLOADS_STATUS_COMMAND) return buildModelDownloadsPayload()
      if (command === MODEL_DOWNLOADS_INSTALL_COMMAND) return installDeferred.promise
      if (command === MODEL_DOWNLOADS_CANCEL_COMMAND) return cancelDeferred.promise
      if (command === ZONOS3_LOAD_COMMAND) return loadDeferred.promise
      if (command === ZONOS3_DELETE_COMMAND) return deleteDeferred.promise
      return { command, args }
    })

    confirmMock.mockResolvedValue(true)

    host = document.createElement('div')
    document.body.appendChild(host)
    app = createApp(Zonos3Models, { active: true })
    app.mount(host)
    await flushAsync()

    return {
      root: host,
      statusRequests,
      installDeferred,
      cancelDeferred,
      loadDeferred,
      deleteDeferred,
      setStatus(payload: unknown) {
        zonos3Payload = payload
      },
    }
  }

  it('opening the section reads the status only and never starts a download', async () => {
    const { root, statusRequests } = await mountSection()

    expect(statusRequests).toEqual([ZONOS3_STATUS_COMMAND])
    const invokedCommands = invokeMock.mock.calls.map((call) => call[0])
    expect(invokedCommands).not.toContain(MODEL_DOWNLOADS_INSTALL_COMMAND)

    expect(root.textContent).toContain('ZONOS3 (voice cloning)')
    expect(root.textContent).toContain('ZONOS3-Mini')
    expect(root.textContent).toContain('Not installed')
    // No raw translation keys leak into the rendered text.
    expect(root.textContent).not.toContain('tts.zonos3.')
    expect(root.textContent).not.toContain('settings.models.')

    expect(findButton(root, 'Download')).not.toBeNull()
    expect(findButton(root, 'Delete from disk')).toBeNull()
  })

  it('rejects a status payload whose backbone section is malformed', async () => {
    const { root, setStatus } = await mountSection()
    expect(root.textContent).toContain('ZONOS3-Mini')

    // backbone.options is not an array: the payload must be rejected as a
    // whole instead of rendering a half-valid state.
    const payload = buildStatusPayload({
      install_state: 'installed',
      components: INSTALLED_COMPONENTS,
    }) as Record<string, unknown>
    payload.backbone = { options: 'nope', selected_value: null, available: true }
    setStatus(payload)
    emitEvent(ZONOS3_MODELS_CHANGED_EVENT, {})
    await flushAsync()

    expect(root.textContent).toContain('Could not load the ZONOS3 status.')
  })

  it('shows download progress and completes the installation', async () => {
    const { root, installDeferred, setStatus } = await mountSection()

    const downloadButton = findButton(root, 'Download')
    expect(downloadButton).not.toBeNull()
    downloadButton!.click()
    await flushAsync()

    expect(invokeMock).toHaveBeenCalledWith(MODEL_DOWNLOADS_INSTALL_COMMAND, {
      packageId: PACKAGE_ID,
    })

    // Before the first progress packet the section shows the preparing state.
    const progressbar = root.querySelector('[role="progressbar"]')
    expect(progressbar).not.toBeNull()
    expect(root.textContent).toContain('Preparing…')

    emitEvent('model-downloads-progress', {
      package_id: PACKAGE_ID,
      received_bytes: 1_200_000_000,
      total_bytes: 2_300_000_000,
    })
    await flushAsync()

    expect(root.textContent).toContain('52%')
    expect(root.textContent).toContain('1.1 GB')
    expect(root.textContent).toContain('2.1 GB')
    const filledProgress = root.querySelector('[role="progressbar"]')
    expect(filledProgress?.getAttribute('aria-valuemax')).toBe('2300000000')
    expect(filledProgress?.getAttribute('aria-valuenow')).toBe('1200000000')
    expect(filledProgress?.getAttribute('aria-valuetext')).toContain('52%')
    expect(findButton(root, 'Cancel')).not.toBeNull()

    setStatus(
      buildStatusPayload({
        install_state: 'installed',
        components: INSTALLED_COMPONENTS,
        disk_bytes: 3_221_225_472,
      }),
    )
    installDeferred.resolve('installed')
    await flushAsync()

    expect(root.textContent).toContain('Installed')
    expect(root.textContent).toContain('On disk: 3 GB')
    expect(root.textContent).toContain('Kit: 3 of 3')
    expect(root.textContent).toContain('Package “ZONOS3-Mini” installed.')
    expect(root.querySelector('[role="progressbar"]')).toBeNull()
    expect(findButton(root, 'Reinstall')).not.toBeNull()
    expect(findButton(root, 'Delete from disk')).not.toBeNull()
    const successMessage = root.querySelector('.zonos3-message--success')
    expect(successMessage?.getAttribute('role')).toBe('status')
  })

  it('cancelling ignores late progress and restores the available state', async () => {
    const { root, installDeferred, cancelDeferred } = await mountSection()

    findButton(root, 'Download')!.click()
    await flushAsync()

    emitEvent('model-downloads-progress', {
      package_id: PACKAGE_ID,
      received_bytes: 1_200_000_000,
      total_bytes: 2_300_000_000,
    })
    await flushAsync()

    findButton(root, 'Cancel')!.click()
    await flushAsync()

    expect(invokeMock).toHaveBeenCalledWith(MODEL_DOWNLOADS_CANCEL_COMMAND, {
      packageId: PACKAGE_ID,
    })

    // A late packet after the cancel request must not move the progress bar.
    emitEvent('model-downloads-progress', {
      package_id: PACKAGE_ID,
      received_bytes: 1_900_000_000,
      total_bytes: 2_300_000_000,
    })
    await flushAsync()

    expect(root.textContent).toContain('Cancelling…')
    const cancelledProgress = root.querySelector('[role="progressbar"]')
    expect(cancelledProgress?.getAttribute('aria-valuenow')).toBe('1200000000')
    expect(findButton(root, 'Cancel')!.disabled).toBe(true)

    cancelDeferred.resolve(undefined)
    installDeferred.resolve('cancelled')
    await flushAsync()

    expect(root.textContent).toContain('Download cancelled.')
    expect(root.textContent).toContain('Not installed')
    expect(root.querySelector('[role="progressbar"]')).toBeNull()
    expect(findButton(root, 'Download')).not.toBeNull()
  })

  it('shows an alert on failure and retry starts a new attempt', async () => {
    let statusPayload: unknown = buildStatusPayload()
    let installCalls = 0
    invokeMock.mockImplementation(async (command: string) => {
      if (command === ZONOS3_STATUS_COMMAND) return statusPayload
      if (command === MODEL_DOWNLOADS_STATUS_COMMAND) return buildModelDownloadsPayload()
      if (command === MODEL_DOWNLOADS_INSTALL_COMMAND) {
        installCalls += 1
        if (installCalls === 1) throw new Error('network down')
        return 'installed'
      }
      return undefined
    })

    host = document.createElement('div')
    document.body.appendChild(host)
    app = createApp(Zonos3Models, { active: true })
    app.mount(host)
    await flushAsync()

    findButton(host, 'Download')!.click()
    await flushAsync()

    const alert = host.querySelector('.package-error[role="alert"]')
    expect(alert).not.toBeNull()
    expect(alert?.textContent).toContain('Could not download the package.')
    expect(findButton(host, 'Retry')).not.toBeNull()
    expect(findButton(host, 'Download')).toBeNull()

    statusPayload = buildStatusPayload({
      install_state: 'installed',
      components: INSTALLED_COMPONENTS,
      disk_bytes: 1024,
    })
    findButton(host, 'Retry')!.click()
    await flushAsync()

    expect(installCalls).toBe(2)
    expect(invokeMock).toHaveBeenNthCalledWith(2, MODEL_DOWNLOADS_INSTALL_COMMAND, {
      packageId: PACKAGE_ID,
    })
    expect(host.textContent).toContain('Installed')
    expect(host.querySelector('.package-error[role="alert"]')).toBeNull()
  })

  it('a partial kit reports completeness, missing groups and reinstall actions', async () => {
    const { root } = await mountSection(
      buildStatusPayload({
        install_state: 'broken',
        outdated: false,
        components: [
          { group: 'backbone', version: 'base-r1', present: true },
          { group: 'shared', version: 'base-r1', present: false },
          { group: 'heads', version: 'heads-r1', present: false },
        ],
        disk_bytes: 858_993_459,
        error_code: 'zonos3.model_incomplete',
      }),
    )

    expect(root.textContent).toContain('Broken')
    expect(root.textContent).toContain('Kit: 1 of 3')
    expect(root.textContent).toContain('On disk: 819 MB')

    const missingAlert = root.querySelector('.package-summary .package-error[role="alert"]')
    expect(missingAlert?.textContent).toContain('Missing: shared, heads')
    expect(root.textContent).toContain(
      'The kit is damaged — mandatory files are missing or fail verification.',
    )

    expect(findButton(root, 'Reinstall')).not.toBeNull()
    const deleteButton = findButton(root, 'Delete from disk')
    expect(deleteButton).not.toBeNull()
    expect(deleteButton!.disabled).toBe(false)
  })

  it('an outdated install shows the warning hint and reinstall', async () => {
    const { root } = await mountSection(
      buildStatusPayload({
        install_state: 'installed_outdated',
        outdated: true,
        components: INSTALLED_COMPONENTS,
        disk_bytes: 3_221_225_472,
      }),
    )

    expect(root.textContent).toContain('Update available')
    const warning = root.querySelector('.package-warning[role="status"]')
    expect(warning?.textContent).toContain('Version or hash mismatch — reinstall recommended.')
    expect(findButton(root, 'Reinstall')).not.toBeNull()
    expect(findButton(root, 'Delete from disk')).not.toBeNull()

    // The explicit memory load follows the contract `installed` precondition,
    // so an outdated kit keeps the button disabled.
    const loadButton = findButton(root, 'Load into memory')
    expect(loadButton).not.toBeNull()
    expect(loadButton!.disabled).toBe(true)
  })

  it('deletion is blocked while the engine occupies memory, unloading still works', async () => {
    const { root } = await mountSection(
      buildStatusPayload({
        install_state: 'installed',
        components: INSTALLED_COMPONENTS,
        disk_bytes: 3_221_225_472,
        load_state: 'busy',
        active_request_id: 17,
      }),
    )

    expect(root.textContent).toContain('In memory:')
    expect(root.textContent).toContain('Busy')

    const deleteButton = findButton(root, 'Delete from disk')
    expect(deleteButton!.disabled).toBe(true)

    const unloadButton = findButton(root, 'Unload from memory')
    expect(unloadButton).not.toBeNull()
    expect(unloadButton!.disabled).toBe(false)
    unloadButton!.click()
    await flushAsync()

    expect(invokeMock).toHaveBeenCalledWith(ZONOS3_UNLOAD_COMMAND, { packageId: PACKAGE_ID })
  })

  it('loading into memory follows runtime events end to end', async () => {
    const { root, loadDeferred, setStatus } = await mountSection(
      buildStatusPayload({
        install_state: 'installed',
        components: INSTALLED_COMPONENTS,
        disk_bytes: 3_221_225_472,
      }),
    )

    const loadButton = findButton(root, 'Load into memory')
    expect(loadButton).not.toBeNull()
    loadButton!.click()
    await flushAsync()

    expect(invokeMock).toHaveBeenCalledWith(ZONOS3_LOAD_COMMAND, { packageId: PACKAGE_ID })

    setStatus(
      buildStatusPayload({
        install_state: 'installed',
        components: INSTALLED_COMPONENTS,
        disk_bytes: 3_221_225_472,
        load_state: 'loading',
      }),
    )
    emitEvent(ZONOS3_RUNTIME_CHANGED_EVENT, { provider_id: PROVIDER_ID, load_state: 'loading' })
    await flushAsync()

    expect(root.textContent).toContain('Loading')
    expect(root.querySelector('.ram-spinner')).not.toBeNull()
    expect(findButton(root, 'Load into memory')).toBeNull()

    setStatus(
      buildStatusPayload({
        install_state: 'installed',
        components: INSTALLED_COMPONENTS,
        disk_bytes: 3_221_225_472,
        load_state: 'loaded',
      }),
    )
    emitEvent(ZONOS3_RUNTIME_CHANGED_EVENT, { provider_id: PROVIDER_ID, load_state: 'loaded' })
    await flushAsync()

    expect(root.textContent).toContain('Loaded')
    expect(findButton(root, 'Unload from memory')).not.toBeNull()

    setStatus(
      buildStatusPayload({
        install_state: 'installed',
        components: INSTALLED_COMPONENTS,
        disk_bytes: 3_221_225_472,
      }),
    )
    emitEvent(ZONOS3_RUNTIME_CHANGED_EVENT, { provider_id: PROVIDER_ID, load_state: 'unloaded' })
    await flushAsync()

    expect(root.textContent).toContain('Not loaded')
    expect(findButton(root, 'Load into memory')).not.toBeNull()
    // The load command promise may still be pending; resolve it to clean up.
    loadDeferred.resolve(undefined)
    await flushAsync()
  })

  it('ignores runtime events for a foreign provider', async () => {
    const { root } = await mountSection(
      buildStatusPayload({
        install_state: 'installed',
        components: INSTALLED_COMPONENTS,
        disk_bytes: 3_221_225_472,
      }),
    )

    emitEvent(ZONOS3_RUNTIME_CHANGED_EVENT, {
      provider_id: 'local-zonos3:other-package',
      load_state: 'loaded',
    })
    await flushAsync()

    expect(root.textContent).toContain('Not loaded')
    expect(findButton(root, 'Unload from memory')).toBeNull()
  })

  it('a stale status response does not overwrite a newer snapshot', async () => {
    const staleStatus = deferred<unknown>()
    const freshPayload = buildStatusPayload({
      install_state: 'installed',
      components: INSTALLED_COMPONENTS,
      disk_bytes: 3_221_225_472,
    })
    let statusCalls = 0
    invokeMock.mockImplementation(async (command: string) => {
      if (command === ZONOS3_STATUS_COMMAND) {
        statusCalls += 1
        return statusCalls === 1 ? staleStatus.promise : freshPayload
      }
      if (command === MODEL_DOWNLOADS_STATUS_COMMAND) return buildModelDownloadsPayload()
      return undefined
    })

    host = document.createElement('div')
    document.body.appendChild(host)
    app = createApp(Zonos3Models, { active: true })
    app.mount(host)
    await flushAsync()

    expect(host!.textContent).toContain('Loading ZONOS3 status…')

    // A models-changed notification starts a second, silent read while the
    // first one is still in flight (e.g. an install finished elsewhere).
    emitEvent(ZONOS3_MODELS_CHANGED_EVENT, {})
    await flushAsync()

    expect(host!.textContent).toContain('Installed')

    // The first, slower response arrives last and must be discarded.
    staleStatus.resolve(buildStatusPayload())
    await flushAsync()

    expect(host!.textContent).toContain('Installed')
    expect(host!.textContent).not.toContain('Not installed')
  })

  it('the models-changed event triggers a silent status re-read', async () => {
    const { root, statusRequests } = await mountSection()

    expect(statusRequests).toHaveLength(1)
    emitEvent(ZONOS3_MODELS_CHANGED_EVENT, {})
    await flushAsync()

    expect(statusRequests).toHaveLength(2)
    expect(root.querySelector('.callout--danger')).toBeNull()
    expect(root.textContent).toContain('ZONOS3-Mini')
  })

  it('deletion asks for confirmation and removes the model', async () => {
    const { root, setStatus, deleteDeferred } = await mountSection(
      buildStatusPayload({
        install_state: 'installed',
        components: INSTALLED_COMPONENTS,
        disk_bytes: 3_221_225_472,
      }),
    )

    findButton(root, 'Delete from disk')!.click()
    await flushAsync()

    expect(confirmMock).toHaveBeenCalledTimes(1)
    const [message, options] = confirmMock.mock.calls[0] as [string, Record<string, unknown>]
    expect(message).toContain('ZONOS3-Mini')
    expect(options.title).toBe('Delete model')
    expect(options.kind).toBe('warning')
    expect(invokeMock).toHaveBeenCalledWith(ZONOS3_DELETE_COMMAND, { packageId: PACKAGE_ID })

    // The backend refreshes its snapshot while (or before) resolving the
    // command; model the same order here.
    setStatus(buildStatusPayload())
    deleteDeferred.resolve(undefined)
    await flushAsync()

    expect(root.textContent).toContain('Model deleted.')
    expect(root.textContent).toContain('Not installed')
    expect(findButton(root, 'Download')).not.toBeNull()
  })

  it('a cancelled confirmation dialog does not invoke deletion', async () => {
    const { root } = await mountSection(
      buildStatusPayload({
        install_state: 'installed',
        components: INSTALLED_COMPONENTS,
        disk_bytes: 3_221_225_472,
      }),
    )

    confirmMock.mockResolvedValue(false)
    findButton(root, 'Delete from disk')!.click()
    await flushAsync()

    expect(confirmMock).toHaveBeenCalledTimes(1)
    expect(invokeMock).not.toHaveBeenCalledWith(ZONOS3_DELETE_COMMAND, expect.anything())
    expect(findButton(root, 'Delete from disk')).not.toBeNull()
  })

  it('a malformed status payload shows the error callout and recovers on retry', async () => {
    let payload: unknown = {}
    invokeMock.mockImplementation(async (command: string) => {
      if (command === ZONOS3_STATUS_COMMAND) return payload
      if (command === MODEL_DOWNLOADS_STATUS_COMMAND) return buildModelDownloadsPayload()
      return undefined
    })

    host = document.createElement('div')
    document.body.appendChild(host)
    app = createApp(Zonos3Models, { active: true })
    app.mount(host)
    await flushAsync()

    const callout = host!.querySelector('.callout--danger[role="alert"]')
    expect(callout).not.toBeNull()
    expect(callout?.textContent).toContain('Could not load the ZONOS3 status.')
    expect(host!.querySelector('.package-row')).toBeNull()

    payload = buildStatusPayload()
    findButton(host!, 'Retry')!.click()
    await flushAsync()

    expect(host!.querySelector('.callout--danger')).toBeNull()
    expect(host!.textContent).toContain('ZONOS3-Mini')
  })

  it('a failed memory load shows an error message', async () => {
    const { root } = await mountSection(
      buildStatusPayload({
        install_state: 'installed',
        components: INSTALLED_COMPONENTS,
        disk_bytes: 3_221_225_472,
      }),
    )

    invokeMock.mockImplementationOnce(async (command: string) => {
      if (command === ZONOS3_LOAD_COMMAND) {
        throw { code: 'zonos3.native_unavailable', message: 'native adapter missing', retryable: true }
      }
      return undefined
    })

    findButton(root, 'Load into memory')!.click()
    await flushAsync()

    const message = root.querySelector('.zonos3-message--error')
    expect(message).not.toBeNull()
    expect(message?.getAttribute('role')).toBe('alert')
    // The backend `zonos3.*` code has no `errors.*` entry yet, so the
    // localized fallback is shown instead of the backend message.
    expect(message?.textContent).toContain('Could not load the model into memory.')
  })

  it('the refresh icon button exposes its accessible name', async () => {
    const { root } = await mountSection()

    const refreshButton = root.querySelector<HTMLButtonElement>(
      'button[aria-label="Refresh ZONOS3 status"]',
    )
    expect(refreshButton).not.toBeNull()
    expect(refreshButton!.getAttribute('title')).toBe('Refresh ZONOS3 status')
  })

  it('shares the install lock with the catalog section started elsewhere', async () => {
    // Task-015 addendum: pendingInstall is module-wide, so a download of a
    // catalog package started by the SettingsModels rows (another
    // useModelDownloads instance) disables this section's own download button
    // until it finishes.
    const { root, installDeferred } = await mountSection()

    let other!: ReturnType<typeof useModelDownloads>
    const scratch = createApp({
      setup() {
        other = useModelDownloads()
        return () => null
      },
    })
    scratch.mount(document.createElement('div'))
    try {
      const foreignInstall = other.installPackage('ruaccent-tiny')
      await flushAsync()

      const download = findButton(root, 'Download')
      expect(download).not.toBeNull()
      expect(download!.disabled).toBe(true)

      // The foreign install finishing releases this section's buttons again.
      installDeferred.resolve('installed')
      expect(await foreignInstall).toBe('installed')
      await flushAsync()
      expect(findButton(root, 'Download')!.disabled).toBe(false)
    } finally {
      scratch.unmount()
    }
  })
})
