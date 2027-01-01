**English | [Русский](../../ru/user/tts.md)**

# TTS providers

[ZONOS3-Mini](zonos3.md) — install the preview model and clone a voice.

Open **TTS**. The `⋯` menu shows or hides provider cards and models; the active
provider always remains visible. Hiding a card retains its settings. Expand a
card, fill in the fields, save, then select it with its provider switch.

Speech languages depend on the selected provider and voice/model, not the
interface language. A Piper voice's language is defined by its installed model.
Russian text preparation still runs before synthesis; see
[language limitations](guide.md#language-support) before speaking another language.

## Silero Bot (Telegram)

1. In **Silero**, open the Telegram connection and sign in.
2. Select a voice after connecting.
3. In Telegram, set **@silero_voice_bot** to MP3 if necessary:
   [change the response format](../faq.md#changing-sileros-response-format).
4. Return to the editor and speak a test phrase.

No TTS API key is required, but a connected Telegram account and network access
are needed. Additional [timeouts and delays](silero-settings.md) are edited manually.

## OpenAI TTS

1. Enter your API key in **OpenAI** and click **Save**.
2. Select alloy, echo, fable, onyx, nova or shimmer: these are the options
   exposed by the TTSBard interface.
3. Configure a proxy if needed and select this provider.

To change playback tempo, use [audio effects](audio-effects.md).

## ElevenLabs

1. Show **ElevenLabs** through `⋯`; the card is hidden by default.
2. Create a key with **Text to Speech — Access**, **Models — Access** and
   **Voices — Read**, enter it and click **Save**. Enable the shared proxy first
   if needed.
3. Wait for the independent voice and model catalogs to load. If one fails,
   retry with its refresh button.
4. Choose a voice and model. Voice and proxy changes apply immediately;
   after changing output format or generation parameters, click **Apply**.
5. Select ElevenLabs and speak a short test phrase.

Catalogs depend on the account and its models, and reload when the key changes.
Text is sent to ElevenLabs. Streaming, voice cloning and playback of external
preview audio are not supported in the application.

## Fish Audio

Set the API key and voice/reference ID, save and select the provider. Audio
format, temperature, sample rate and proxy use configure synthesis at the
provider. TTSBard post-processing is configured separately under Audio.

## Local HTTP server

Start a compatible TTS server, such as TITTS.py for TTS Voice Wizard's Locally
Hosted mode. Set its URL (default `http://127.0.0.1:8124`), save and select it.
TTSBard requests audio from this URL. It is different from the
[incoming server](input-server.md), which receives text on port `10101`.

## Piper

Piper synthesizes speech inside TTSBard without a separate HTTP server.

1. In **Settings → General → Folders**, click **Open** next to **Program data
   (audio cache and models)**. Create `models\piper` and put matching `name.onnx` and
   `name.onnx.json` voice files there.
2. Open **TTS** and click **Refresh model list** in the Piper card.
3. Show a hidden model through `⋯` if necessary.
4. Select a **Piper** row and wait until ready.
5. Speak a test phrase using **Voice only**.

```text
%LOCALAPPDATA%\ttsbard\models\piper\
  name.onnx
  name.onnx.json
```

For a custom data folder use `models\piper` inside it. Models are also discovered
in `<process working directory>\models\piper`; a valid working-directory model
takes precedence for duplicate IDs. The working directory depends on how you
start the application and may differ from the executable folder.
Legacy `%APPDATA%\ttsbard\models` migrate on startup to `models` under the
current data folder without overwriting existing files. Resolve differing
copies manually; see [folders and moving data](guide.md#folders-and-moving-data).

`espeak-ng-data` ships with the application. TTSBard searches application
resources, application data, the working directory and beside the executable;
system eSpeak NG discovery remains available if local data is absent.
Phonemization readiness is checked before loading the voice. Restore missing or
corrupted data or the eSpeak NG installation, then restart.

The voice and configuration must match; a configuration from another voice will
not work. After installation Piper itself needs no network. RUAccent is separate
text processing with its own [model package](ruaccent.md).

### Sentence synthesis and pauses

Select a voice in the Piper card. In the settings below the model list,
**Synthesize by sentences** is on by default for each model without saved
settings. Set **Extra pause between sentences, ms** to a value from 0 to
1000. At 0 ms the voice keeps its natural pauses. Turning off sentence
synthesis processes the whole text in one pass and keeps the pause value
for when you turn the setting back on.

Piper detects sentence boundaries from punctuation and line breaks.
TTSBard also recognizes a boundary after a period followed by a lowercase
letter, as in “Ready. let's start”. Each detected segment is synthesized
separately, and the extra pause is inserted only between segments, on top
of the voice's natural pauses. Initials, common abbreviations such as
“Dr.” and “etc.”, decimals, and ellipses do not create this extra boundary
on their own. TTSBard may mistake an uncommon abbreviation for the end of
a sentence.

Settings are saved separately for each model. Changes apply to new
submissions without restarting. To hear a new pause setting on a familiar
phrase, submit it again. Playing a history entry uses the saved recording
while its WAV file is in the cache.

## Pocket TTS

Pocket TTS synthesizes speech locally on CPU without external servers, API keys,
or dedicated GPUs. Powered by the Kyutai architecture (Mimi neural audio codec +
FlowLM autoregressive language model), it runs via ONNX Runtime within TTSBard's
native Rust runtime.

### Models and Installation

Model packages are installed via the built-in catalog in **Settings → Models**:
- **Shtorm RU v2 Fast** — Russian voice cloning model from a reference audio clip,
  optimized for fast inference (INT8 quantization);
- **Shtorm RU v2 Slow** — Russian voice cloning model with more expressive intonations;
- **Kyutai English** — English voice cloning model from a reference WAV;
- **xVibePocketTTS v0.1.0** — Russian voice cloning model from a reference WAV,
  available for evaluation under the catalog license.

Catalog downloads go into `models\pocket\<package-id>` under the current program
data folder (by default `%LOCALAPPDATA%\ttsbard`). TTSBard also looks in
`models\pocket` under the working directory. Each catalog package
contains a `config.yaml` manifest, weights, a tokenizer (SentencePiece for
Russian, JSON for English), and a set of ONNX graphs (`mimi_encoder`,
`text_conditioner`, `flow_lm_main`, `flow_lm_flow`, `mimi_decoder`).

### Voice Modes

1. **Voice cloning (`reference_wav`):**
   - In the Pocket TTS card, click **"Choose WAV"** to select an audio file containing
     a voice sample.
   - Click **"Listen"** to preview the active reference audio via the preview device.
   - Click **"Prepare"** to normalize and adapt the reference file for optimal neural
     synthesis (detailed below).
2. **Preset voices (`voice_state`):**
   - If the package includes bundled voice states (`embeddings/*.safetensors`),
     a dropdown menu will list the available voices. Select the desired voice
     without supplying an audio clip.

### Prepare a voice sample

Pocket TTS accepts WAV files from 0.05 to 12 seconds long. For voice cloning,
**5–8 seconds** is usually enough.

1. **Choose a complete sentence with a single voice.** You can use a recording
   or a clip of synthesized speech. Look for natural intonation and leave a
   short pause after the last word. If the sentence is longer than 12 seconds,
   choose a shorter one you can keep intact. Avoid music, echo, and other voices.
2. **Export the clip as WAV.** If you have an MP3 or a longer recording, open it
   in Audacity, select the sentence, and choose **File → Export Audio**.
   Set the export range to **Current Selection**, the format to **WAV**, and the
   encoding to **Signed 16-bit PCM**. Mono at 44.1 kHz works for a typical export.
   Renaming the extension does not convert an MP3. If you have the original
   audio before MP3 compression, use it.
   [Audacity manual](https://manual.audacityteam.org/man/file_export_dialog.html)
3. **Check the sample in Pocket TTS.** Click **Choose WAV**, preview the file
   with **Listen**, then click **Prepare** and synthesize a test sentence.
   Preparing the sample saves a separate mono copy at 24 kHz and adjusts its
   volume.

### Why Reference Normalization is Essential

Acoustic investigation of the Mimi + FlowLM pipeline revealed critical physical
behavior:

1. **No amplitude invariance in the Mimi encoder:**
   `mimi_encoder` lacks built-in automatic gain control or input normalization.
   The raw amplitude scale of the input audio passes directly into the latent space
   and into FlowLM.
2. **Pitch (F0) collapse on loud references:**
   When given a typical loud studio recording (active speech RMS ~0.15–0.20 or
   peaked at 0 dBFS), FlowLM **depresses the fundamental frequency (F0) by 1.5–2.5
   semitones** (`-1.7..-2.4 st`), and halves the intonation range (IQR). A female voice
   sounds unnaturally deep, muffled, and flat, while male voices lose articulation.
3. **Pitch inflation on quiet references:**
   If the input is too quiet (RMS below 0.03), FlowLM artificially shifts the pitch
   upward (`+3..+5 st`), making deep male voices unnaturally high.
4. **Treble attenuation in the Mimi codec:**
   The Mimi codec naturally attenuates frequencies above 2 kHz by 3.7–5.4 dB (dropping
   the spectral centroid by 80–105 Hz) even in roundtrip encode-decode. Starting
   with a muffled reference makes the synthetic speech noticeably dark.

**The optimal F0 calibration target** across both female and male voices is an
active speech level of **`RMS ~0.045–0.050 (~ -26 dBFS)`**.

### The "Prepare" Function (Reference Normalization)

Use **Prepare** next to the selected WAV to bring the sample to the input level
used in the Pocket TTS tests.

1. The app reads the original WAV and creates a separate copy.
2. The audio is downmixed to mono and resampled to 24 kHz.
3. The app estimates the speech level using 20 ms frames whose RMS is at least
   10% of the overall RMS.
4. The app adjusts gain toward **`RMS = 0.048`** while keeping peaks below or
   equal to `0.98`.
5. The prepared copy is saved to `%APPDATA%\ttsbard\pocket-references\<package-id>.wav`,
   and the model immediately switches to this optimized file.

### Automatic Output Gain Compensation

Because the normalized reference (RMS ~0.048) causes raw model output to be quieter
(`out_rms ~0.04–0.05`), the TTSBard Pocket TTS runtime applies automatic soft gain
compensation:
- Output PCM is gently boosted toward **`RMS = 0.12`** (with peak limit `0.95` and a
  maximum boost factor of 4.0×).

## Fallback synthesis

The **Fallback synthesis** row stays below the scrollable provider list in
the **TTS** panel. It starts collapsed and shows the switch, the **Reserve
settings** button and the reserve provider's name when ready. Piper and
Pocket TTS entries include the engine name. You can collapse the settings
while the mode is enabled.

The mode is off by default.

1. Turn on **Reserve for primary failures**. If you haven't chosen a reserve,
   the settings open automatically.
2. Pick a provider in **Reserve**. The list includes configured providers
   hidden through the `⋯` menu. The reserve uses its saved voice.
3. Adjust **Primary timeout, s** (5–600, default 90) and **Phrases via reserve**
   (1–10, default 5) as needed.

The fallback timeout runs from the start of the primary provider call until
the app receives the audio, including any download. A provider may have its
own timeout for an individual step, such as waiting for a response. If the
provider returns an error, the app tries the reserve immediately.

The selected radio button identifies the primary provider. Choose a reserve
of a different type. If the reserve is unset, unavailable or of the same type,
the collapsed row explains the problem. Click the row or its arrow to open
the settings. An existing choice stays saved.

If the primary provider fails, the reserve speaks the current phrase. By
default, the next five phrases count down when playback starts through the
reserve. The **Reserve active** indicator shows the remaining count. Hover over
it for the reason. At zero, the indicator says **Primary check from the next phrase**.
Use the **Try primary** button (circular arrow) to bring that attempt forward
while the count is above zero. The row shows **Checking the primary** during
the attempt. A notification appears when the app switches to the reserve and
when it returns to the primary. Another provider failure restarts the countdown.
If the provider rejects a specific text, the app tries the reserve for that
phrase alone and shows **Phrase via reserve**. Cancellation and audio-output
failures leave the reserve inactive. Voice checks, previews and
history replays have no effect on the countdown.

While enabled and ready, the reserve card and the selected Piper or Pocket
TTS model row show a **Reserve** badge. The card stays visible even if hidden
through the `⋯` menu. The reserve badge becomes accented during synthesis and
playback. Disabling or reassigning it reapplies the saved visibility setting.

If both providers fail, the **Playback** window shows both errors and offers
**Retry** and **Skip**. The queue keeps processing later jobs. Restarting the
app resets the countdown. Queued jobs keep the provider pair saved when they
were accepted.

## Check your setup

New jobs use the selected provider. Accepted jobs retain their provider and voice.
If silent, check provider status, queue and output in the
[FAQ](../faq.md#tts-does-not-speak).
