**English | [Русский](../../ru/user/zonos3.md)**

# ZONOS3-Mini in TTSBard · preview

Use a ZONOS3-enabled TTSBard build on Windows x64 with an AVX2 CPU. Allow about 1.1 GiB of disk space for the model. Speech runs locally without a GPU, Python or a separate server.

## 1. Open the data folder

In the preview build, open **Settings → General → Folders → Program data (audio cache and models)**. The default is `%LOCALAPPDATA%\ttsbard`. If you changed it, use the folder shown in Settings. Exit TTSBard, including the tray app.

Create `models\zonos3\zonos3-mini` inside that folder. Reuse any existing directories.

## 2. Download four files

Create the four subfolders listed on the right inside `zonos3-mini`. Download each linked file to the matching path.

| Download | Path inside `zonos3-mini` |
|---|---|
| [backbone-ptq.gguf](https://huggingface.co/Zyphra/ZONOS3-Mini/resolve/8843977b1f3340c2bd8d7082692809ad5189e33c/gguf/backbone-ptq.gguf?download=true) | `backbone\backbone-ptq.gguf` |
| [zac-keep2.gguf](https://huggingface.co/Zyphra/ZONOS3-Mini/resolve/8843977b1f3340c2bd8d7082692809ad5189e33c/gguf/zac-keep2.gguf?download=true) | `codec\zac-keep2.gguf` |
| [spk-encoder.gguf](https://huggingface.co/Zyphra/ZONOS3-Mini/resolve/8843977b1f3340c2bd8d7082692809ad5189e33c/gguf/spk-encoder.gguf?download=true) | `speaker\spk-encoder.gguf` |
| [zonos3_mini_heads_ru.json](https://raw.githubusercontent.com/Zyphra/ZONOS3-Mini/9d9dfaae33f8b8303f22966e7b047fb976f261b2/assets/laci_heads/zonos3_mini_heads_ru.json) | `laci_heads\zonos3_mini_heads_ru.json` |

If your browser displays the JSON as text, press **Ctrl+S** and save it with the original `.json` extension. Check for an extra `.txt` suffix. This build does not require `steer.gguf`.

## 3. Add a voice and test speech

1. Restart TTSBard. Check that the kit appears as installed in **Settings → Models → ZONOS3**.
2. Open **TTS → ZONOS3** and select **Import WAV**. Try 6–10 seconds of clean speech from one person without music or echo. Mono 16-bit PCM at 44.1 kHz is a good starting format. Use your own voice or a recording you have permission to use.
3. Select the voice and activate **ZONOS3-Mini** using the model selector. Send “Привет! Ты уже дома?” from the input panel. The first request can take several seconds.

The play button beside a voice plays the reference recording. Send text to hear synthesized speech.

If the model is missing, check the first file against the default path `%LOCALAPPDATA%\ttsbard\models\zonos3\zonos3-mini\backbone\backbone-ptq.gguf`, then check the other filenames and subfolders. If the ZONOS3 card is missing, verify that you launched the preview build.
