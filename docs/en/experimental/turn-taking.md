**English | [Русский](../../ru/experimental/turn-taking.md)**

# How to claim your turn in a conversation

> [Labs](README.md) **Available since 1.11.0.** This feature is experimental.

Someone in voice chat asks which way to approach. You start typing, but
your team has already moved on to the next decision. A quick **“One sec,
I'm typing”** could get their attention and give you time to finish.

## How it works

The “Claim your turn in the conversation” command lives in the Labs panel.

1. Turn the command on and pick one sound file (wav, mp3, ogg, flac).
   “Preview” plays the clip through your local speakers only. If the local
   output matches the virtual microphone, playback is refused: the check
   never leaks the clip to the broadcast.
2. Choose one of three ways to trigger it (no keys are taken by default):
   - **Global hotkey** in “Hotkeys” (“Claim your turn in the conversation”, right after background input) — works from a game or any other window;
   - **Key interception** in “Key interception” — a single key intercepted outside TTSBard;
   - **Main-window local hotkey** in the “Main window” group of “Hotkeys” — works only while the main TTSBard window is active, including the editor in normal and compact modes, leaving the key free in games.
3. One press — one run. Holding the key longer than the clip does not
   repeat the signal; releasing it allows the next press. No windows open
   and the focus stays where it was.

The clip goes through the regular speech tract: speakers, the virtual
microphone and VBAN play it when those outputs are enabled, at their own
volumes. Outputs are never turned on automatically. Check the outputs in
Audio. If only speakers are enabled, your teammates will not hear the signal.
If speech is playing, the signal plays after the current phrase and before
the remaining phrases. Pressing again while the signal loads or waits does
not add another copy. Pressing again during the signal restarts it. No text is sent
anywhere: not to chat, not to history, not to speech synthesis.

During background input the command stays silent: text capture keeps
priority. Labs does not need to be open for the command to work.

## Why it might help

In [Jean Fox Tree's experiments](https://people.ucsc.edu/~foxtree/Publications_files/foxtree.2001.ms.pdf),
listeners recognized words faster after hearing “uh.” The researchers
found no such effect for “um.” Listeners can pick up on cues that more
speech is coming, and the particular cue matters.

In their [guidelines for online meetings](https://communicationfirst.org/wp-content/uploads/2025/03/Best-Practices-for-Online-Meetings-with-AAC-Users-by-AAC-Users-v1.pdf),
people who use augmentative and alternative communication ask others to
give them time to type before changing the subject. We'd like to find out
whether a dedicated button helps people ask for that pause in games and
on streams.

**What we'd like to learn.** Do people wait for your reply? Is a phrase
or a familiar sound easier to understand? Can teammates hear the cue in
time if another message is already playing?

[All experiments](README.md)
