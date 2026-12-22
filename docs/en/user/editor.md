**English | [Русский](../../ru/user/editor.md)**

# Editor, routes and shortcuts

For initial TTS configuration, start with the [user guide](guide.md).

To type a message while the game stays active, try [background input on Windows](../experimental/background-input.md).

## Global shortcuts

| Default | Action |
|---|---|
| `Ctrl+Shift+F2` | Show Sound panel |
| `Ctrl+Shift+F3` | Show and focus the main window above others |
| `Ctrl+Shift+F4` | Pause/resume playback |
| `Ctrl+Shift+F5` | Stop playback |
| `Ctrl+Shift+F6` | Repeat the last phrase |
| `Ctrl+Shift+F7` | Show Playback control |
| `Ctrl+Shift+P` | Select an area for one-shot OCR |
| `Ctrl+F` | Return focus to the previous window |

## Configure shortcuts

Open **Hotkeys** in the sidebar, choose a function and click its combination
field. Held modifiers appear immediately, and the first press of the main key
fixes the shortcut: there is nothing to wait for or to save manually —
validation and saving start on their own. Before the fix, `Esc`, the cancel
button, another field, focus loss, minimizing to the tray or closing the
window cancel the recording.

While recording, the app's own shortcuts do not fire, and the captured press
does not trigger the action by itself. On a conflict the previous assignments
stay, and the app names the action that already occupies the shortcut.
Sound panel, main window, playback actions/control,
return-focus and the main-window local “Claim your turn in the conversation”
bindings can be customized.

You can also assign global shortcuts for background input and the turn-taking
cue. A local main-window shortcut toggles virtual PTT. Set the actual voice
chat key in [Labs](../experimental/README.md).

**If a shortcut shows “Unavailable”.** The binding is saved, but Windows
could not register it. If another app uses the shortcut, release it there or
close that app. Select **Retry activation** in the action’s row. You do not
need to record the shortcut again. If it remains unavailable, try another one.

**New shortcut rules.** Global shortcuts with letters, top-row digits, Space,
`Tab` and `Enter` require `Ctrl`, `Alt` or `Win`. F1–F12 require any modifier,
and `F12` additionally warns that Windows reserves it for debugging. A single
global key warns that its usual action in other programs may become
unavailable. `Num Lock` cannot be assigned. Main-window local shortcuts with
letters, top-row digits, Space, `Tab` and `Enter` also require `Ctrl`, `Alt`
or `Win`; F1–F12 and NumPad keys work without modifiers. The editor follows
its own rules, such as a single `F7`. Existing assignments keep working: the
new rules apply when you change or clear a key.

NumPad keys can be assigned to global shortcuts, local main-window actions and
editor actions. Turn on Num Lock for NumPad digits and the decimal key — for
global and local shortcuts alike; NumPad arithmetic keys work with Num Lock
either on or off. With Num Lock off the block performs navigation: those
presses reach the editor as ordinary `Home`, arrows and so on and are not
recorded. NumPad `Enter` cannot be assigned: globally it shares the key with
`Enter`, locally it is excluded from assignments.

### Local editor shortcuts

The **Editor** section applies only inside CodeMirror and the tab bar. These
are not registered as Windows system shortcuts. You can change each combination
and turn it on or off in the **Editor** section of the Hotkeys panel.

| Default | Action |
|---|---|
| `Ctrl+E` | Show spelling corrections for the word at the cursor |
| `Ctrl+Enter` | Speak and keep editing |
| `Alt+Enter` | Speak with the clear-text setting inverted for this send |
| `Ctrl+Alt+Enter` | Speak, retain text and keep editing |
| `F7` / `Shift+F7` | Next/previous spelling error |
| `Ctrl+Tab` / `Ctrl+Shift+Tab` | Next/previous tab |
| `Ctrl+R` | Cycle phrase route (off by default) |
| `Ctrl+T` | Toggle typing state delivery to WebView/VTube Studio/VRChat (off by default) |
| `Ctrl+W` | Quick editor mode (off by default) |
| `Ctrl+H` | Phrase history |
| `Ctrl+U` | Place stresses once |

Letter bindings use physical keys and work in both Russian/English layouts.
Ordinary Enter performs the configured Quick editor action: collapse, return
focus or stay. Ctrl+Enter always keeps the window open and refocuses the editor;
it does not disable Quick editor for the next ordinary Enter.

The full editor shows an Enter-action hint beside Speak, including the binding
for sending and continuing. Compact mode uses an icon with the hint in its
tooltip and accessible label.

### Editor font and size

The top card under **Settings → Editor** selects text font and size **12–32 px**,
with a sample. Choices include Default, System, Arial, Georgia and Consolas;
the initial size is **16 px**. Changes immediately affect working tabs and
compact mode and persist without losing text/undo history. Controls are briefly
disabled while saving; retry if a save fails.

### Keep text after sending

By default, successful sending clears text. Enable the keep-text setting under
Settings → Editor to retain it for corrections or repetition; use Ctrl+A to
replace it when done. Text clearing and window behavior are independent:

- **Alt+Enter** inverts clearing for one send while applying the usual Quick
  editor action.
- **Ctrl+Alt+Enter** always sends, retains text and keeps the editor focused.

Repeating identical text with the same voice/provider and unchanged effects
uses the local phrase cache instead of spending provider quota.

### Autocomplete

Suggestions come from your dictionary, phrase history, AI continuations and
quick replacements. Usage frequency affects ranking but is not displayed.
Disable **Show autocomplete suggestions** under **Settings → Editor → Proofing
and suggestions** to stop opening the list and querying local/AI sources.
Successfully sent phrases still populate history; re-enabling suggestions uses
the statistics accumulated meanwhile.
**AI text continuation (autocomplete)** controls only AI; both switches must be
on for AI suggestions. Manual [AI continuation](ai-text.md) is separate.

### Phrase history

History retains the last 500 sent phrases. Replaying uses the selected entry,
even if several entries have identical text. Open with Ctrl+H. The list may
show stress markers actually sent to TTS. Replace/append actions insert clean
text without technical Silero/Piper markers for editing and resending.

## Application layout

### Sidebar

- **Text**: editor.
- **TTS**: providers and voices.
- **Audio**: devices and volume.
- **WebView**: OBS server.
- **Twitch Chat**: Twitch API or classic IRC.
- **VTube Studio**: connection and typing action.
- **[VRChat](../integrations/vrchat.md)**: text/typing over OSC.
- **OCR**: local screen recognition.
- **Input server**: incoming text for speech.
- **Quick insert**: replacements/presets.
- **Hotkeys**, **Key interception**, **Settings**: supporting tools.

Sound panel is a separate floating window opened from the title bar or a global
hotkey, not a sidebar page.

### Integration status in the title bar

WebView, Twitch, VTube Studio, VRChat and Input server icons appear when active
or in error; stopped integrations are hidden. VRChat means OSC sending is
enabled, not that a client acknowledged connection. Manual start-failure details
are also available on each integration panel. Hover for details. Normal/compact
icons are indicators; Mono error icons open the error on click.

### Compact mode

Toggle with the bottom-right button or Ctrl+M, configurable in Hotkeys' main
window section. The editor and bottom actions remain. The **…** menu shows or
hides tabs in either normal/compact mode. This persists across restarts and
leaving Mono without losing tabs or text; shortcuts still switch tabs. Incoming
keeps tabs visible so you can return to text.

Resize both axes using window edges: minimum 300 × 300 physical pixels,
maximum equivalent to 800 × 630 logical pixels at the Windows scale. Dimensions
are saved. Resizing is disabled while history is open; its list scrolls inside.

The **…** menu's Mono action works in normal/compact mode, including empty
text and disabled AI. From normal mode it uses the saved compact size;
switching compact ↔ Mono preserves size. Mono hides the title bar, tabs,
history and bottom actions, retaining text and active tab. A thin top drag strip
offers minimize and return-to-compact controls. Only integration errors appear;
click for details without expanding. The corner button restores the normal
window while remembering Mono as the compact view.
**Start in compact mode** under Settings → General restores the last view/size.

### Minimizing, the tray and quitting

Minimizing does not stop speech or integrations.

- **Autostart.** Under Settings → General → Startup and window behavior you can
  enable **Launch at Windows sign-in** (per-user) and **Start minimized to tray**.
  Manual launch always opens the window in the chosen mode.
- **Minimize.** Under **When minimizing**, choose whether `—` and system minimize
  keep the window on the taskbar (default) or hide it to the tray. Applies immediately.
- **Close button (`×`).** Normal and compact title bars include `×` next to
  minimize. Under **On close button click**, choose **Hide to tray** (default) or
  **Exit app**. When hidden, TTSBard keeps running and you can exit from the tray menu.
- **Restore** via the tray icon/menu or starting TTSBard again from Start/a
  shortcut. The same window, text and queue return. If a disconnected monitor
  leaves the window off-screen or mostly invisible, it is centered on the
  primary monitor. Startup performs the same check and saves the recovered position.
- **Quit** with `Alt+F4` in the main window, the system close command or tray
  **Quit** always exits and saves data regardless of the `×` setting.
- **One instance** runs per Windows session. A second launch asks the existing
  instance to show its window and exits.

## Text processing

Basic preparation resolves route prefixes, expands quick inserts and, when
enabled, converts numbers to words following the interface language
(English or Russian). [AI](ai-text.md) and
[RUAccent](ruaccent.md) are additional steps.

### Sending prefixes

| Prefix | Example | Destinations |
|---|---|---|
| None | `Hello everyone` | The selected tab route |
| `!` | `!Hello` | Voice + WebView + VRChat, no Twitch |
| `!!` | `!!Hello` | TTS only |
| `!t` | `!t Hello` | Twitch only, no speech |

External destinations receive text only when enabled. `!t` must be a complete
leading word (end of input or followed by a space). `!thanks` keeps the ordinary
single-`!` behavior. A prefix takes precedence over the selected route.

### Phrase route

The route selector shows current destinations and updates while you type a
prefix. Mouse selection rewrites the leading prefix; the list opens upward.

- **Everywhere**: voice + WebView + Twitch + VRChat.
- **No Twitch** (`!`): voice + WebView + VRChat.
- **Voice only** (`!!`).
- **Twitch only** (`!t`): requires Twitch to be connected, changes the button to send
  to Twitch and creates no synthesis job.

Everywhere is listed without a “no prefix” label: absence of a prefix uses the
tab's selected route. Icons/descriptions enumerate permitted destinations;
disabled integrations receive nothing. Incoming routes include VRChat in
Everywhere/No Twitch, not Voice/Voice + Twitch.

Voice routes send text to the selected Twitch, WebView and VRChat destinations
when playback starts. Cancellation or failure before playback prevents delivery
to those destinations. **Twitch only** sends text directly.

The star saves a default route for empty editors/new tabs. A successful send
resets the tab route to that default. Delivery errors preserve text and route
so you can correct and resend.

### Typing state

The typing switch beside the route controls WebView, VTube Studio and VRChat
updates. Turning it off while typing first sends the final stopped-typing state,
then suppresses new updates. It persists and applies in normal/compact modes.

### Quick insert

| Syntax | Purpose | Example |
|---|---|---|
| `\key` | Replace a preset code | `\name` + space expands to its configured name |
| `%username` | Replace a username | `%admin` + space expands to its configured value |

Configure replacement/username lists under **Quick insert**.

### Number conversion

With a Russian interface, conversion agrees with the following word:

| Input | Result |
|---|---|
| `У меня 5 яблок` | `У меня пять яблок` |
| `1 книга` | `одна книга` |
| `2` | `два` |
| `5 книг` | `пять книг` |
| `123` | `сто двадцать три` |
| `-10` | `минус десять` |

With an English interface, including regional tags such as `en-GB`, the same
digits become English words:

| Input | Result |
|---|---|
| `I have 5 apples` | `I have five apples` |
| `123` | `one hundred twenty-three` |
| `-10` | `minus ten` |

Conversion follows the selected interface language, not the voice, and runs
before AI correction and TTS. The language of the text itself is not detected.
Any other interface language leaves numbers unchanged.

You can turn the built-in conversion off with **Convert numbers to words**
under **Settings → Editor**, directly below the font card. It is off for new
profiles. Existing profiles keep their choice; legacy files without this
setting retain enabled conversion. The choice persists
between launches. Disabling it skips only this conversion: quick-insert
replacements, routes, [AI correction](ai-text.md) and [RUAccent](ruaccent.md)
still apply. Digits produced by replacements also skip this conversion.
External integrations keep their existing text delivery settings;
AI may still convert numbers according to its prompt.

Gender adjustment for 1 and 2 uses a heuristic based on the next word's ending;
it can be wrong. Other words are left unchanged: this is not full grammatical
inflection.

## Spellchecking

Offline spell checking uses a built-in **Russian** dictionary. English and
other spelling dictionaries cannot currently be selected or installed through
interface language packs. English words may be underlined as unknown.
Enable it under **Settings → Editor →
Proofing and suggestions**. Unknown words get a red wavy underline. Right-click
a word, or use Ctrl+E at the cursor, for up to five corrections. Up/Down selects,
Enter applies, Escape closes. Only the selected occurrence changes. Clicking
outside or switching tabs also closes the menu.
F7/Shift+F7 navigate current errors within the editor.
If the dictionary fails to load, an unavailable message appears and underlines
stop. After fixing the files, checking resumes automatically on the next input.

The microphone and VBAN controls belong to the main window rather than the editor. Their shortcuts are in the Main window group and also disable the output for Sound panel. See [audio output controls](audio-outputs.md).
