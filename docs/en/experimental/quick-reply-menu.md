**English | [Русский](../../ru/experimental/quick-reply-menu.md)**

# Quick reply wheel

> [Labs](README.md) **Concept.** The wheel is not implemented yet.

Your fingers are on WASD when a teammate asks if you need help. You could
press **Ctrl+Q** to say “No.” But was that the shortcut for “No” or “Wait”?

The wheel builds on the original idea behind the [TTSBard sound panel](../user/soundpanel.md):
show what each key plays. For games, we'd keep just a few frequent replies
within reach of WASD. Tap a side button on your mouse, see **Q — No** over
the game straight away, then tap **Q** and keep playing. No reaching across
the keyboard, looking at a second monitor or typing a message.

We want to find out which approach takes less attention away from the game.
Direct hotkeys often mean remembering a different combination with Ctrl,
Shift or Alt for each reply. The wheel has one button to open it, then
each reply takes a single key with no modifier. Seeing the choices might
help, though a familiar **Ctrl+Q** could still be easier.

## Press once to open, then choose

Press a hotkey, a single intercepted key or a side button on your mouse.
A small window would appear without taking focus from the game. You can
release the button right away.

For example, open the menu with your mouse button and press **E**.
TTSBard would say “Got it” and close the menu. **Esc** would dismiss it
without speaking.

## What the window would show

The first design is a single wheel or a compact square. During setup,
you'd use the center to assign the button that opens the menu. Each
position around it pairs a key label with a reply. This example leaves
WASD available for movement.

| Left | Center | Right |
|:---:|:---:|:---:|
| **1** Thanks | **2** On my way | **3** One sec |
| **Q** No | **Open menu** · Mouse 4 | **E** Got it |
| **Z** Help me | **X** Wait | **C** Watch out |

You'd be able to change both the keys and the phrases. If V is easier
to reach than 2, for example, you could assign V to “On my way.” The
label at the top would then show **V**.

## What happens to game controls

While the menu is open, TTSBard would temporarily intercept the reply
keys and the cancel key. In this example, E would speak a reply even if
you normally use it to open a door. Once the menu closes, E opens doors
again. A key you're already holding when the menu opens shouldn't trigger
a reply.

Some full-screen games may hide the window. We'd like to test displaying
the menu on a second monitor in those cases.

**What we'd like to learn.** In the middle of a game, is it easier to say
“No” with Ctrl+Q or to open the wheel and tap Q? Does your answer change
when you have eight replies to choose from?

[All experiments](README.md)
