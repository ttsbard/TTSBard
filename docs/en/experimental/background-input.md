**English | [Русский](../../ru/experimental/background-input.md)**

# Background input on Windows

> [Labs](README.md) **Available since 1.11.0.** This feature is experimental.

If your game pauses when you switch windows, try typing in TTSBard while the
game stays active. During capture, the keyboard controls the editor. End
capture to use the keyboard in your game again.

## Start and stop typing

1. Keep the game active. If TTSBard is running in the system tray, you can
   leave it there. You can also keep the editor visible on a second monitor.
2. Press the assigned shortcut — **Ctrl+Shift+F8** by default. Wait for
   **Typing into TTSBard** and the caret. While you see “Waiting for the
   editor...”, keystrokes can still reach the game.
3. Type your message. You can move the caret, select and delete text, undo
   edits and use suggestions.
4. Press **Enter** to release the keyboard and send the message through the
   selected route. **Esc** ends capture and keeps your draft without sending.
   If a suggestion is open, Enter may accept it first and Esc may dismiss it.
   Press the assigned shortcut again to cancel capture.

If TTSBard was hidden in the system tray, capture temporarily shows the
editor above ordinary windows without taking focus from the game. The window returns to the tray
when you send your message, cancel capture or capture is interrupted.
A window that was already visible stays on screen.

Capture stops if you switch windows or close the game. If the editor stops
responding for three seconds, TTSBard releases the keyboard automatically.
When testing a game, check both whether it keeps focus and whether the scene
continues without pausing. The two results can differ.

## Choose a shortcut or a single key

- **Shortcut.** In **Hotkeys**, find **No-focus text capture** in the global
  group. You can change or disable the shortcut there.
- **Single key.** Enable **Key interception**, select **Record a key**, press
  an unused key, choose **No-focus text capture** and click the check mark.
  Other applications cannot use that key while interception is enabled.
  Pick a key you do not need in the game.

The actual assignments are shown in the **Labs** panel, in the **Background
input** section: the current shortcut on one side, all interception keys on
the other. Edit them in their own sections; the Labs updates right away and
without a restart. If the shortcut is disabled or interception is off, the Labs
shows a note next to the keys.

## Why the keyboard layout changes independently

TTSBard starts each session with the active window’s keyboard layout. Once
capture starts, the editor handles the intercepted keys. **Alt+Shift**,
**Ctrl+Shift** and **Win+Space** cycle through installed layouts for this
session. Check the indicator in TTSBard. The Windows taskbar may still show
the original layout.

For example, start with EN in the game, switch to RU in TTSBard, type a
message and press Enter. The game keeps EN. The next session starts with
the game’s layout again.

## Sound cues in the Labs

The **Labs** panel shows the two independent cues of the **Background input**
section as the “Input start” and “Input end” columns. Both are disabled by
default.

- **Input start** sounds once when capture is confirmed and keystrokes
  reach the editor.
- **Input end** sounds once after capture ends. Your keyboard is available
  to the game again.

Each cue without its own file uses the built-in sound. The whole field opens
the file picker; after a pick the file is copied into the TTSBard data folder
(`sounds/background-input/`), the field shows the original name and the full
path is available as a tooltip. The original file stays in place. **Preview**
plays the cue, and a separate button stops an ongoing playback. “Restore the
built-in sound” clears the chosen copy (it is unavailable for the built-in
sound). Both cues and previews use the Speakers output
selected in Audio. The cue volume slider sets a percentage of the speaker
volume. When Speakers is off, cues stay silent and Preview shows a reminder
to enable Speakers.

Pick, save and playback errors are shown in the Labs and never break the
capture itself. A failed replacement keeps the previous selection, and
cancelling the dialog changes nothing. A failed capture start and a
cancellation before confirmation stay silent; the end cue does not confirm
delivery or speech of the message.

## Possible improvements

For single-monitor setups, we are considering a small status indicator or a
floating line showing the text and layout. The readiness and release sounds
are already available in the Labs panel (see above). In other cases use the
[main editor](../user/editor.md) to check capture status.
