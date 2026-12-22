<script setup lang="ts">
import { ref, onMounted, onUnmounted, watch, shallowRef, computed, nextTick } from 'vue'
import { EditorView, keymap, placeholder, drawSelection } from '@codemirror/view'
import { Compartment, EditorState, Annotation, Prec } from '@codemirror/state'
import { defaultKeymap, historyKeymap, history, redo, isolateHistory } from '@codemirror/commands'
import {
  autocompletion,
  closeCompletion,
  completionStatus,
  selectedCompletionIndex,
} from '@codemirror/autocomplete'
import { invoke } from '@tauri-apps/api/core'
import { forEachDiagnostic } from '@codemirror/lint'
import { useEditorSettings, useHotkeysSettings } from '../../composables/useAppSettings'
import { createSpellLinter } from './spellLinter'
import { SPELLCHECK_SOURCE } from './spellLinter'
import { useSpellcheck } from '../../composables/useSpellcheck'
import { useSpellContextMenu } from './spellContextMenu'
import { createCompletionSources } from './completionSources'
import { restoreEditorState, syncEditorToTab } from './tabEditorSync'
import { matchesEditorHotkey, shouldEnterSubmit, shouldEscapeSubmit } from './keymapArbitration'
import { applyCaptureKey } from './captureEditor'
import { scheduleCaptureCaret } from './captureCaret'
import type { CaptureEditorResult, CaptureKeyPayload } from '../../types/capture'
import { isNoFocusCaptureActive, setNoFocusCaptureActive } from '../../composables/noFocusCaptureState'
import { editorFontCssStack, toEditorFontFamily, parseEditorFontSize, EDITOR_FONT_SIZE_DEFAULT } from '../../utils/editorFont'
import SpellContextMenu from './SpellContextMenu.vue'
import { t } from '../../i18n'

const props = withDefaults(
  defineProps<{
    modelValue: string
    /** Identity of the tab the editor session belongs to. */
    editorKey: string
    /** Per-tab editor sessions (document, selection, undo/redo history). */
    stateCache: Map<string, EditorState>
    placeholder?: string
    replacements?: Record<string, string>
    usernames?: Record<string, string>
    editorHeightPx?: string
    /**
     * While true the session does not accept user input (ROADMAP-145). External
     * replacements — the submit clear, tab switches — keep working: only
     * typing is refused.
     */
    locked?: boolean
  }>(),
  {
    placeholder: '',
    replacements: () => ({}),
    usernames: () => ({}),
    editorHeightPx: '340px',
    locked: false,
  }
)

const emit = defineEmits<{
  'update:modelValue': [value: string]
  'user-edit': []
  enter: []
  'submit-continue': []
  esc: []
}>()

const editorRef = ref<HTMLDivElement>()
const view = shallowRef<EditorView | null>(null)
const ExternalUpdate = Annotation.define<boolean>()
const captureActive = ref(false)
let captureCaret: HTMLDivElement | null = null

// ROADMAP-145: the input lock is a per-instance compartment, never a module
// singleton — one editor component, one compartment, so a reconfigure always
// targets the live view. It is configured from the current prop inside
// createExtensions(), which every way of installing a state goes through
// (createState, restoreEditorState, setState): a tab restored while locked
// comes back locked without relying on the prop watcher.
const lockCompartment = new Compartment()

function lockExtensions(locked: boolean) {
  return [EditorState.readOnly.of(locked), EditorView.editable.of(!locked)]
}

const editorSettings = useEditorSettings()
const hotkeySettings = useHotkeysSettings()
const { checkWords, enabled, available } = useSpellcheck()

const editorFontFamily = computed(() => {
  return editorFontCssStack(toEditorFontFamily(editorSettings.value?.font_family))
})

const editorFontSize = computed(() => {
  const size = parseEditorFontSize(editorSettings.value?.font_size_px) ?? EDITOR_FONT_SIZE_DEFAULT
  return `${size}px`
})

const rootStyle = computed(() => ({
  '--editor-height': props.editorHeightPx,
  '--editor-font-family': editorFontFamily.value,
  '--editor-font-size': editorFontSize.value,
}))
const spellLinter = createSpellLinter(checkWords, () => enabled.value)
const {
  menuState,
  selectedSuggestionIndex,
  closeMenu,
  isMenuOpen,
  openFromEvent,
  openAtCursor,
  applySuggestion,
  selectSuggestion,
  selectSuggestionAt,
  applySelectedSuggestion,
} = useSpellContextMenu(view, enabled)

const rep = ref(props.replacements)
const usr = ref(props.usernames)
watch(() => props.replacements, (v) => { rep.value = v }, { immediate: true })
watch(() => props.usernames, (v) => { usr.value = v }, { immediate: true })

const ttsTheme = EditorView.theme({
  '&': {
    border: '1px solid var(--color-border-strong)',
    borderRadius: '0 0 6px 6px',
    background: 'var(--input-bg-strong)',
    boxShadow: '0 2px 16px rgba(var(--rgb-black), 0.03)',
    minHeight: 'var(--editor-height, 340px)',
    transition: 'border-color 0.2s ease, box-shadow 0.2s ease',
  },
  '&.cm-focused': {
    outline: 'none',
    borderColor: 'color-mix(in srgb, var(--color-accent) 40%, var(--color-border-strong))',
  },
  '.cm-scroller': {
    fontFamily: 'var(--editor-font-family, var(--font-mono))',
    fontSize: 'var(--editor-font-size, 1rem)',
    lineHeight: '1.6',
    color: 'var(--color-text-primary)',
    minHeight: 'var(--editor-height, 340px)',
    overflow: 'auto',
  },
  '.cm-content': {
    padding: '0.5rem 0.5rem',
    minHeight: '100%',
    caretColor: 'var(--color-text-primary)',
    fontFamily: 'var(--editor-font-family, var(--font-mono))',
    fontSize: 'var(--editor-font-size, 1rem)',
    lineHeight: '1.6',
    color: 'var(--color-text-primary)',
  },
  '.cm-cursor': {
    borderLeftColor: 'var(--color-text-primary)',
  },
  '.cm-selectionBackground': {
    background: 'rgba(var(--rgb-accent), 0.2) !important',
  },
  '&.cm-focused .cm-selectionBackground': {
    background: 'rgba(var(--rgb-accent), 0.3) !important',
  },
  '&.capture-active .cm-selectionBackground': {
    background: 'rgba(var(--rgb-accent), 0.35) !important',
  },
  '.cm-selectionMatch': {
    background: 'rgba(var(--rgb-accent), 0.15) !important',
  },
  '.cm-placeholder': {
    color: 'var(--color-text-muted)',
    fontSize: 'var(--editor-font-size, 1rem)',
    fontFamily: 'var(--editor-font-family, var(--font-mono))',
    lineHeight: '1.6',
    // Rendered inside .cm-content, which already carries the editor padding —
    // an extra padding here doubles the inset of the placeholder text.
    padding: '0',
  },
  '.cm-activeLine': {
    background: 'transparent',
  },
  '.cm-tooltip-autocomplete': {
    backgroundColor: 'var(--color-bg-elevated)',
    border: '1px solid var(--color-border-strong)',
    borderRadius: '8px',
    boxShadow: 'var(--shadow-soft)',
    fontFamily: 'var(--font-mono)',
    fontSize: '0.9rem',
  },
  '.cm-tooltip-autocomplete ul li[aria-selected]': {
    backgroundColor: 'rgba(var(--rgb-accent), 0.2)',
    color: 'var(--color-text-primary)',
  },
  '.cm-tooltip-autocomplete ul li': {
    color: 'var(--color-text-secondary)',
  },
  '.cm-lintRange': {
    textDecoration: 'underline wavy var(--color-danger)',
    textUnderlineOffset: '3px',
  },
  '.cm-diagnosticText': {
    color: 'var(--color-danger)',
  },
})

const { hybridSource, presetSource } = createCompletionSources({
  invoke,
  isAutocompleteEnabled: () => editorSettings.value?.autocomplete_enabled ?? true,
  isAiCompletionEnabled: () => editorSettings.value?.ai_completion ?? false,
  getReplacements: () => rep.value,
  getUsernames: () => usr.value,
})

function createKeymap() {
  const baseBindings = keymap.of([
    {
      key: 'Enter',
      run: (targetView) => {
        if (shouldEnterSubmit(completionStatus(targetView.state), selectedCompletionIndex(targetView.state))) {
          emit('enter')
          return true
        }
        return false
      },
    },
    {
      key: ' ',
      run: (targetView) => {
        // ROADMAP-145: the input lock (readOnly + editable=false) blocks CM's
        // own commands but not a programmatic dispatch, so the expansion must
        // refuse explicitly. Returning false falls through to bindings whose
        // commands check readOnly themselves.
        if (targetView.state.readOnly) return false
        const doc = targetView.state.doc.toString()
        const pos = targetView.state.selection.main.head
        const beforeCursor = doc.slice(0, pos)

        const replacementMatch = beforeCursor.match(/\\([^\s]+)$/)
        if (replacementMatch) {
          const key = replacementMatch[1]
          const replacement = rep.value[key]
          if (replacement) {
            const pattern = `\\${key}`
            const from = pos - pattern.length
            targetView.dispatch({
              changes: { from, to: pos, insert: replacement + ' ' },
              selection: { anchor: from + replacement.length + 1 },
            })
            return true
          }
        }

        const usernameMatch = beforeCursor.match(/%([^\s]+)$/)
        if (usernameMatch) {
          const key = usernameMatch[1]
          const username = usr.value[key]
          if (username) {
            const pattern = `%${key}`
            const from = pos - pattern.length
            targetView.dispatch({
              changes: { from, to: pos, insert: username + ' ' },
              selection: { anchor: from + username.length + 1 },
            })
            return true
          }
        }

        return false
      },
    },
    { key: 'Mod-Shift-z', run: redo, preventDefault: true },
    ...defaultKeymap,
    ...historyKeymap,
  ])

  const escapeBinding = Prec.highest(
    keymap.of([
      {
        key: 'Escape',
        run: (targetView) => {
          if (isMenuOpen()) {
            closeMenu()
            return true
          }

          const status = completionStatus(targetView.state)
          const selIndex = selectedCompletionIndex(targetView.state)

          if (status === 'active' || status === 'pending') {
            closeCompletion(targetView)
          }

          if (shouldEscapeSubmit(status, selIndex)) {
            emit('esc')
          }

          return true
        },
      },
    ]),
  )

  return [baseBindings, escapeBinding]
}

function moveToSpellIssue(targetView: EditorView, direction: 1 | -1): boolean {
  const issues: Array<{ from: number; to: number }> = []
  forEachDiagnostic(targetView.state, (diagnostic, from, to) => {
    if (diagnostic.source === SPELLCHECK_SOURCE) issues.push({ from, to })
  })
  if (issues.length === 0) return false

  issues.sort((a, b) => a.from - b.from)
  const cursor = targetView.state.selection.main.head
  const index = direction > 0
    ? issues.findIndex((issue) => issue.from > cursor)
    : [...issues].reverse().findIndex((issue) => issue.to < cursor)
  const target = index === -1
    ? (direction > 0 ? issues[0] : issues[issues.length - 1])
    : (direction > 0 ? issues[index] : issues[issues.length - 1 - index])

  targetView.dispatch({
    selection: { anchor: target.from, head: target.to },
    effects: EditorView.scrollIntoView(target.from, { y: 'center' }),
  })
  targetView.focus()
  return true
}

function handleEditorHotkey(event: KeyboardEvent, targetView: EditorView): boolean {
  if (!targetView.hasFocus) return false
  const bindings = hotkeySettings.value?.editor
  if (!bindings) return false

  let handled = false
  if (matchesEditorHotkey(bindings.submit_continue, event)) {
    emit('submit-continue')
    handled = true
  } else if (matchesEditorHotkey(bindings.edit_word, event)) {
    handled = openAtCursor()
  } else if (matchesEditorHotkey(bindings.next_spelling_error, event)) {
    handled = moveToSpellIssue(targetView, 1)
  } else if (matchesEditorHotkey(bindings.previous_spelling_error, event)) {
    handled = moveToSpellIssue(targetView, -1)
  }

  if (handled) {
    event.preventDefault()
    event.stopPropagation()
  }
  return handled
}

function handleSpellMenuKeydown(event: KeyboardEvent): boolean {
  if (!isMenuOpen()) return false

  const direction = event.key === 'ArrowDown' ? 1 : event.key === 'ArrowUp' ? -1 : null
  if (direction !== null) {
    if (!selectSuggestion(direction)) return false
  } else if (event.key === 'Enter') {
    if (!applySelectedSuggestion()) return false
  } else {
    return false
  }

  event.preventDefault()
  event.stopPropagation()
  return true
}

function createExtensions() {
  return [
    ttsTheme,
    drawSelection(),
    placeholder(props.placeholder),
    spellLinter,
    EditorView.lineWrapping,
    lockCompartment.of(lockExtensions(props.locked)),
    EditorView.domEventHandlers({
      keydown: (event, targetView) =>
        handleSpellMenuKeydown(event) || handleEditorHotkey(event, targetView),
    }),
    history(),
    ...createKeymap(),
    autocompletion({
      override: [hybridSource, presetSource],
      closeOnBlur: true,
      selectOnOpen: false,
      icons: true,
      defaultKeymap: true,
    }),
    EditorView.updateListener.of((update) => {
      if (captureActive.value && (update.docChanged || update.selectionSet || update.geometryChanged)) {
        updateCaptureCaret()
      }
      if (!update.docChanged) return
      closeMenu()
      const isExternal = update.transactions.some(tr => tr.annotation(ExternalUpdate) !== undefined)
      if (isExternal) return
      emit('update:modelValue', update.state.doc.toString())
      emit('user-edit')
    }),
    EditorView.theme({
      '&': { height: 'auto' },
    }),
  ]
}

function createState(doc: string) {
  return EditorState.create({ doc, extensions: createExtensions() })
}

function updateCaptureCaret() {
  if (!captureActive.value || !captureCaret || !view.value || !editorRef.value) return
  scheduleCaptureCaret(view.value, editorRef.value, captureCaret)
}

function beginCapture() {
  if (!view.value) return
  captureActive.value = true
  setNoFocusCaptureActive(true)
  view.value.dom.classList.add('capture-active')
  if (!captureCaret && editorRef.value) {
    captureCaret = document.createElement('div')
    captureCaret.className = 'capture-caret'
    captureCaret.setAttribute('aria-hidden', 'true')
    editorRef.value.appendChild(captureCaret)
  }
  updateCaptureCaret()
}

function endCapture() {
  captureActive.value = false
  setNoFocusCaptureActive(false)
  view.value?.dom.classList.remove('capture-active')
  captureCaret?.remove()
  captureCaret = null
}

function applyCapture(payload: CaptureKeyPayload): CaptureEditorResult {
  const v = view.value
  if (!v) return { action: 'cancel' }
  if (payload.command === 'escape' && isMenuOpen()) {
    closeMenu()
    return { action: 'none' }
  }
  if (payload.kind === 'text') closeMenu()
  const result = applyCaptureKey(v, payload, rep.value, usr.value)
  return result
}

onMounted(() => {
  if (!editorRef.value) return
  const cached = props.stateCache.get(props.editorKey)
  const state = cached
    ? restoreEditorState(cached, createExtensions())
    : createState(props.modelValue)
  view.value = new EditorView({
    state,
    parent: editorRef.value,
  })
  if (!isNoFocusCaptureActive()) view.value.focus()

  // The tab may have been edited externally while the editor was unmounted
  // (e.g. the incoming tab), so bring the restored session up to date.
  if (props.modelValue !== state.doc.toString()) {
    dispatchExternalReplacement(view.value, props.modelValue)
  }

  const v = view.value!

  v.dom.addEventListener('contextmenu', (e: Event) => {
    if (openFromEvent(e as MouseEvent)) {
      e.preventDefault()
    }
  })

  v.scrollDOM.addEventListener('scroll', () => {
    closeMenu()
    updateCaptureCaret()
  }, { passive: true })

  document.addEventListener('mousedown', onDocMouseDown)
})

function onDocMouseDown(e: MouseEvent) {
  if (!isMenuOpen()) return
  const menuEl = document.querySelector('.spell-context-menu')
  if (menuEl && !menuEl.contains(e.target as Node)) {
    closeMenu()
  }
}

function openSpellMenu() {
  openAtCursor()
}

onUnmounted(() => {
  document.removeEventListener('mousedown', onDocMouseDown)
  endCapture()
  const v = view.value
  if (v) {
    // Keep the session (including undo/redo history) alive for the next mount.
    props.stateCache.set(props.editorKey, v.state)
    v.destroy()
    view.value = null
  }
})

function dispatchExternalReplacement(v: EditorView, doc: string) {
  const currentDoc = v.state.doc.toString()
  v.dispatch({
    changes: { from: 0, to: currentDoc.length, insert: doc },
    annotations: [ExternalUpdate.of(true), isolateHistory.of('full')],
  })
}

watch([() => props.editorKey, () => props.modelValue], ([newKey, newVal], [oldKey]) => {
  const v = view.value
  if (!v) return
  syncEditorToTab({
    surface: {
      get state() { return v.state },
      setState: (state) => v.setState(restoreEditorState(state, createExtensions())),
      replaceExternalDoc: (doc) => dispatchExternalReplacement(v, doc),
    },
    cache: props.stateCache,
    docOf: (state) => state.doc.toString(),
    prevKey: oldKey,
    nextKey: newKey,
    nextDoc: newVal,
    createState: (doc) => createState(doc),
  })
})

watch(available, (val) => {
  if (!val) closeMenu()
})

// A lock change is a reconfigure, not a state replacement: the document,
// selection and undo history stay as they are. The dispatch happens inside
// Vue's flush, before any later key event can be delivered.
watch(() => props.locked, (locked) => {
  view.value?.dispatch({ effects: lockCompartment.reconfigure(lockExtensions(locked)) })
})

watch(() => editorSettings.value?.autocomplete_enabled, (enabled) => {
  if (enabled === false && view.value) closeCompletion(view.value)
})

watch([editorFontFamily, editorFontSize], () => {
  void nextTick().then(() => {
    view.value?.requestMeasure()
  })
})

function focus() {
  if (isNoFocusCaptureActive()) return
  view.value?.focus()
}

/**
 * Whether DOM focus currently sits on this editor's text surface — the content
 * DOM itself or its focusable scroller (a click on a locked editor can land
 * there instead of `<body>`). Embedded interactive UI that CodeMirror places
 * in the editor DOM but outside the scroller — the search panel input and its
 * buttons, tooltips — keeps its own focus: it is a deliberate control, not the
 * text surface, so the parent's post-unlock restore must leave it alone.
 */
function ownsDomFocus(): boolean {
  const v = view.value
  if (!v) return false
  const active = document.activeElement
  if (active === null) return false
  return active === v.contentDOM || v.scrollDOM.contains(active)
}

interface EditorDiagnosticSummary {
  /** The live editor session belongs to the tab the sender model came from. */
  editor_is_sender: boolean
  /**
   * The live document equals the expected sender text. Only meaningful when
   * `editor_is_sender` is true — for any other tab the comparison is against
   * the wrong document by construction.
   */
  editor_matches: boolean
}

/**
 * ROADMAP-145: a narrow, content-free summary for the parent's post-flush
 * diagnostic comparison. The expected sender text never leaves this function:
 * the comparison is local, and neither the live document text nor the
 * expected text is logged or returned through IPC.
 */
function diagnosticSummary(senderKey: string, expectedText: string): EditorDiagnosticSummary | null {
  const v = view.value
  if (!v) return null
  return {
    editor_is_sender: props.editorKey === senderKey,
    editor_matches: v.state.doc.toString() === expectedText,
  }
}

defineExpose({ focus, openSpellMenu, diagnosticSummary, ownsDomFocus, beginCapture, endCapture, applyCapture })
</script>

<template>
  <div ref="editorRef" class="tts-editor" :style="rootStyle" @click="focus()" />
  <SpellContextMenu
    :visible="menuState.visible"
    :suggestions="menuState.suggestions"
    :selected-suggestion-index="selectedSuggestionIndex"
    :x="menuState.x"
    :y="menuState.y"
    @apply="applySuggestion"
    @select="selectSuggestionAt"
    @close="closeMenu"
  />
  <div v-if="enabled && !available" class="spell-unavailable">{{ t('editor.spell.dictionary_unavailable') }}</div>
</template>

<style scoped>
.tts-editor {
  position: relative;
  width: 100%;
  margin-bottom: 0;
}

.tts-editor :deep(.capture-caret) {
  position: absolute;
  width: 1.5px;
  background: var(--color-text-primary);
  pointer-events: none;
  z-index: 8;
  animation: capture-caret-blink 1.1s step-end infinite;
}

@media (prefers-reduced-motion: reduce) {
  .tts-editor :deep(.capture-caret) {
    animation: none;
    opacity: 1;
  }
}

@keyframes capture-caret-blink {
  0%, 49% { opacity: 1; }
  50%, 100% { opacity: 0; }
}

.tts-editor :deep(.cm-editor) {
  min-height: var(--editor-height, 340px);
  height: auto;
}

.tts-editor :deep(.cm-editor .cm-scroller) {
  min-height: var(--editor-height, 340px);
}

.spell-unavailable {
  margin-top: var(--ui-hint-gap);
  font-size: var(--ui-text-size-hint);
  font-weight: var(--ui-text-weight-hint);
  color: var(--color-text-muted);
  font-family: var(--font-mono);
  opacity: 0.7;
}
</style>
