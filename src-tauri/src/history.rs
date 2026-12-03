use anyhow::{Context, Result};
use chrono::Utc;
use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use std::collections::hash_map::DefaultHasher;
use std::collections::HashMap;
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;

use crate::config::replace_file_atomically;

const PHRASE_HISTORY_SIZE: usize = 500;

static HISTORY_WRITE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn history_write_lock() -> &'static Mutex<()> {
    HISTORY_WRITE_LOCK.get_or_init(|| Mutex::new(()))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub word: String,
    pub count: u32,
    pub last_used: i64,
}

/// Russian vowel characters (the same set used by the stress adapters).
fn is_russian_vowel(ch: char) -> bool {
    matches!(
        ch,
        'А' | 'а'
            | 'Е'
            | 'е'
            | 'Ё'
            | 'ё'
            | 'И'
            | 'и'
            | 'О'
            | 'о'
            | 'У'
            | 'у'
            | 'Ы'
            | 'ы'
            | 'Э'
            | 'э'
            | 'Ю'
            | 'ю'
            | 'Я'
            | 'я'
    )
}

/// Remove Piper stress markers (U+0301 combining acute after each stressed
/// vowel) from provider text.
fn strip_piper_markers(text: &str) -> String {
    text.chars().filter(|c| *c != '\u{0301}').collect()
}

/// Remove Silero stress markers (`+` immediately before a Russian vowel).
/// A `+` that is not immediately followed by a Russian vowel stays literal.
fn strip_silero_markers(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut result = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '+' && i + 1 < chars.len() && is_russian_vowel(chars[i + 1]) {
            i += 1;
            continue;
        }
        result.push(chars[i]);
        i += 1;
    }
    result
}

/// Derive the clean insert text from provider text by stripping the provider's
/// stress markers. Piper uses U+0301 after the stressed vowel; Silero inserts
/// `+` before the stressed Russian vowel. Unknown/plain providers return the
/// input unchanged.
pub fn strip_provider_markers(text: &str, provider: &str) -> String {
    match provider.to_ascii_lowercase().as_str() {
        "piper" => strip_piper_markers(text),
        "silero" => strip_silero_markers(text),
        _ => text.to_string(),
    }
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct PhraseEntry {
    // provider_text — provider-specific текст (с маркерами ударений), который
    // отправляется в TTS, участвует в cache key и отображается в истории, чтобы
    // пользователь видел фактические ударения.
    pub id: String,
    pub provider_text: String,
    pub insert_text: String,
    pub count: u32,
    pub last_used: i64,
    pub provider: String,
    pub voice: String,
    pub cache_key: String,
}

// Backwards-compatible deserialization: старый phrase_history.json хранил одно
// поле `text`. Новый формат хранит явные `provider_text` и `insert_text`.
// При чтении legacy-записи `provider_text` сохраняет старое значение, а
// `insert_text` выводится из него снятием provider-specific markers.
impl<'de> Deserialize<'de> for PhraseEntry {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct PhraseEntryRaw {
            #[serde(default)]
            id: String,
            #[serde(default)]
            text: String,
            #[serde(default)]
            provider_text: String,
            #[serde(default)]
            insert_text: String,
            #[serde(default)]
            count: u32,
            #[serde(default)]
            last_used: i64,
            #[serde(default)]
            provider: String,
            #[serde(default)]
            voice: String,
            #[serde(default)]
            cache_key: String,
        }

        let raw = PhraseEntryRaw::deserialize(deserializer)?;

        let provider_text = if !raw.provider_text.is_empty() {
            raw.provider_text
        } else {
            raw.text
        };
        let insert_text = if !raw.insert_text.is_empty() {
            raw.insert_text
        } else {
            strip_provider_markers(&provider_text, &raw.provider)
        };

        Ok(PhraseEntry {
            id: raw.id,
            provider_text,
            insert_text,
            count: raw.count,
            last_used: raw.last_used,
            provider: raw.provider,
            voice: raw.voice,
            cache_key: raw.cache_key,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct NgramData {
    pub bigrams: HashMap<String, HashMap<String, u32>>,
    pub trigrams: HashMap<String, HashMap<String, u32>>,
}

fn trigram_key(w1: &str, w2: &str) -> String {
    format!("{}||{}", w1, w2)
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct HistoryData {
    pub entries: Vec<HistoryEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PhraseSuggestion {
    pub text: String,
    pub count: u32,
}

#[derive(Debug)]
pub struct HistoryManager {
    path: PathBuf,
    ngram_path: PathBuf,
    phrase_path: PathBuf,
    data: RwLock<HistoryData>,
    ngrams: RwLock<NgramData>,
    phrases: RwLock<Vec<PhraseEntry>>,
    /// Monotonic counters bumped on each in-place mutation. Used to make
    /// rollback after a failed persist conditional: the snapshot is restored
    /// only when no concurrent writer has built on top of our mutation.
    history_version: AtomicU64,
    phrase_version: AtomicU64,
}

fn clean_token(token: &str) -> String {
    token
        .trim_matches(|c: char| !c.is_alphanumeric())
        .to_lowercase()
}

/// Serialize and persist the *current* history/ngram state while holding only
/// the global history write lock (never the manager's RwLock guards), so
/// readers are not blocked by fsync.
///
/// Serialization reads the freshest published state while the global lock is
/// held, which keeps the final file contents equal to the final in-memory
/// state even when several writers race: a later writer always writes a
/// superset of what an earlier writer saw.
fn persist_history_current(
    path: &Path,
    ngram_path: &Path,
    data: &RwLock<HistoryData>,
    ngrams: &RwLock<NgramData>,
) -> Result<()> {
    let _lock = history_write_lock().lock();

    let content =
        serde_json::to_string_pretty(&*data.read()).context("Failed to serialize history")?;
    replace_file_atomically(path, content.as_bytes())
        .with_context(|| format!("Failed to persist history to {:?}", path))?;

    let content =
        serde_json::to_string_pretty(&*ngrams.read()).context("Failed to serialize ngrams")?;
    replace_file_atomically(ngram_path, content.as_bytes())
        .with_context(|| format!("Failed to persist ngrams to {:?}", ngram_path))?;

    Ok(())
}

/// Serialize and persist the *current* phrases state under the global history
/// write lock only (see [`persist_history_current`] for the rationale).
fn persist_phrases_current(path: &Path, phrases: &RwLock<Vec<PhraseEntry>>) -> Result<()> {
    let _lock = history_write_lock().lock();

    let content =
        serde_json::to_string_pretty(&*phrases.read()).context("Failed to serialize phrases")?;
    replace_file_atomically(path, content.as_bytes())
        .with_context(|| format!("Failed to persist phrases to {:?}", path))?;

    Ok(())
}

impl HistoryManager {
    pub fn new(path: PathBuf, ngram_path: PathBuf, phrase_path: PathBuf) -> Self {
        let _ = fs::create_dir_all(path.parent().unwrap_or(&path));

        let data = fs::read_to_string(&path)
            .ok()
            .and_then(|c| serde_json::from_str::<HistoryData>(&c).ok())
            .unwrap_or_default();

        let ngrams = fs::read_to_string(&ngram_path)
            .ok()
            .and_then(|c| serde_json::from_str::<NgramData>(&c).ok())
            .unwrap_or_default();

        let phrases = fs::read_to_string(&phrase_path)
            .ok()
            .and_then(|c| serde_json::from_str::<Vec<PhraseEntry>>(&c).ok())
            .unwrap_or_default();

        HistoryManager {
            path,
            ngram_path,
            phrase_path,
            data: RwLock::new(data),
            ngrams: RwLock::new(ngrams),
            phrases: RwLock::new(phrases),
            history_version: AtomicU64::new(0),
            phrase_version: AtomicU64::new(0),
        }
    }

    pub fn record_text(&self, text: &str) -> Result<()> {
        let tokens: Vec<String> = text
            .split_whitespace()
            .filter(|t| t.len() >= 2)
            .map(clean_token)
            .filter(|t| t.len() >= 2)
            .collect();

        if tokens.is_empty() {
            return Ok(());
        }

        // Mutate in place under the write locks — no full dataset clones — and
        // release the locks BEFORE the file writes (see persist_history_current).
        let mut data = self.data.write();
        let mut ngrams = self.ngrams.write();

        for token in &tokens {
            if let Some(entry) = data.entries.iter_mut().find(|e| e.word == *token) {
                entry.count += 1;
                entry.last_used = Utc::now().timestamp();
            } else {
                data.entries.push(HistoryEntry {
                    word: token.clone(),
                    count: 1,
                    last_used: Utc::now().timestamp(),
                });
            }
        }

        for window in tokens.windows(2) {
            *ngrams
                .bigrams
                .entry(window[0].clone())
                .or_default()
                .entry(window[1].clone())
                .or_insert(0) += 1;
        }

        for window in tokens.windows(3) {
            let key = trigram_key(&window[0], &window[1]);
            *ngrams
                .trigrams
                .entry(key)
                .or_default()
                .entry(window[2].clone())
                .or_insert(0) += 1;
        }

        drop(ngrams);
        drop(data);

        // Publish-immediately semantics: the mutation is already visible to
        // readers. A write failure still returns Err but leaves the in-memory
        // state internally consistent (it simply stays ahead of the file).
        // This deliberately avoids cloning the full data/ngrams datasets just
        // to roll back; no existing test requires persist-before-publish here.
        persist_history_current(&self.path, &self.ngram_path, &self.data, &self.ngrams)
    }

    pub fn suggest(&self, query: &str, limit: usize) -> Vec<HistoryEntry> {
        if query.is_empty() {
            return Vec::new();
        }

        let query_lower = query.to_lowercase();
        let data = self.data.read();

        let mut results: Vec<HistoryEntry> = data
            .entries
            .iter()
            .filter(|e| e.word.contains(&query_lower))
            .cloned()
            .collect();

        results.sort_by(|a, b| b.count.cmp(&a.count).then(b.last_used.cmp(&a.last_used)));
        results.truncate(limit);
        results
    }

    pub fn suggest_phrase(&self, context: &str, limit: usize) -> Vec<PhraseSuggestion> {
        let words: Vec<&str> = context
            .split_whitespace()
            .filter(|w| !w.is_empty())
            .collect();

        if words.is_empty() {
            return Vec::new();
        }

        let ngrams = self.ngrams.read();
        let mut suggestions: Vec<PhraseSuggestion> = Vec::new();

        if words.len() >= 2 {
            let w1 = words[words.len() - 2].to_lowercase();
            let w2 = words[words.len() - 1].to_lowercase();
            let key = trigram_key(&w1, &w2);
            if let Some(next_words) = ngrams.trigrams.get(&key) {
                for (next_word, count) in next_words.iter() {
                    suggestions.push(PhraseSuggestion {
                        text: next_word.clone(),
                        count: *count,
                    });
                }
            }
        }

        if let Some(last_word) = words.last() {
            let w = last_word.to_lowercase();
            if let Some(next_words) = ngrams.bigrams.get(&w) {
                for (next_word, count) in next_words.iter() {
                    if !suggestions.iter().any(|s| s.text == *next_word) {
                        suggestions.push(PhraseSuggestion {
                            text: next_word.clone(),
                            count: *count,
                        });
                    }
                }
            }
        }

        suggestions.sort_by_key(|b| std::cmp::Reverse(b.count));
        suggestions.truncate(limit);
        suggestions
    }

    pub fn clear(&self) -> Result<()> {
        let mut data = self.data.write();
        let mut ngrams = self.ngrams.write();

        // Rare user-triggered operation: snapshot for rollback is acceptable
        // here so a failed write leaves the in-memory history untouched.
        let data_snapshot = data.clone();
        let ngrams_snapshot = ngrams.clone();

        *data = HistoryData::default();
        *ngrams = NgramData::default();

        let my_version = self.history_version.fetch_add(1, Ordering::SeqCst) + 1;

        drop(ngrams);
        drop(data);

        if let Err(e) =
            persist_history_current(&self.path, &self.ngram_path, &self.data, &self.ngrams)
        {
            let mut data = self.data.write();
            let mut ngrams = self.ngrams.write();
            if self.history_version.load(Ordering::SeqCst) == my_version {
                *data = data_snapshot;
                *ngrams = ngrams_snapshot;
            }
            return Err(e);
        }
        Ok(())
    }

    // Контракт нормализации фраз: храним provider_text.trim(); дедупликация и
    // поиск — case-insensitive по подстроке (to_lowercase()). См. также
    // get_phrases. Не менять без обновления обоих методов — это сломает
    // дедупликацию/поиск.
    pub fn record_phrase(&self, text: &str) -> Result<()> {
        self.record_phrase_with_meta(text, text, "", "", "")
    }

    pub fn record_phrase_with_meta(
        &self,
        provider_text: &str,
        insert_text: &str,
        provider: &str,
        voice: &str,
        cache_key: &str,
    ) -> Result<()> {
        let trimmed = provider_text.trim();
        let insert_trimmed = insert_text.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        let trimmed_lower = trimmed.to_lowercase();
        let now = Utc::now().timestamp();

        let mut phrases = self.phrases.write();
        // Phrase history is bounded (PHRASE_HISTORY_SIZE), so a snapshot clone
        // for rollback is cheap and keeps persist-before-publish semantics: a
        // failed write must not expose the unpersisted entry.
        let snapshot = phrases.clone();

        let found = if provider.is_empty() && voice.is_empty() {
            phrases
                .iter_mut()
                .find(|e| e.provider_text.trim().to_lowercase() == trimmed_lower)
        } else {
            let prov_lower = provider.to_lowercase();
            let voice_lower = voice.to_lowercase();
            phrases.iter_mut().find(|e| {
                e.provider_text.trim().to_lowercase() == trimmed_lower
                    && e.provider.to_lowercase() == prov_lower
                    && e.voice.to_lowercase() == voice_lower
                    && e.cache_key == cache_key
            })
        };

        if let Some(existing) = found {
            existing.count += 1;
            existing.last_used = now;
            existing.provider_text = trimmed.to_string();
            existing.insert_text = insert_trimmed.to_string();
            if !cache_key.is_empty() {
                existing.provider = provider.to_string();
                existing.voice = voice.to_string();
                existing.cache_key = cache_key.to_string();
            }
        } else {
            phrases.push(PhraseEntry {
                id: uuid::Uuid::new_v4().to_string(),
                provider_text: trimmed.to_string(),
                insert_text: insert_trimmed.to_string(),
                count: 1,
                last_used: now,
                provider: provider.to_string(),
                voice: voice.to_string(),
                cache_key: cache_key.to_string(),
            });
        }

        while phrases.len() > PHRASE_HISTORY_SIZE {
            if let Some(oldest_pos) = phrases
                .iter()
                .enumerate()
                .min_by_key(|(_, e)| e.last_used)
                .map(|(i, _)| i)
            {
                phrases.remove(oldest_pos);
            } else {
                break;
            }
        }

        let my_version = self.phrase_version.fetch_add(1, Ordering::SeqCst) + 1;

        drop(phrases);

        if let Err(e) = persist_phrases_current(&self.phrase_path, &self.phrases) {
            // Roll back the in-memory change so a failed write never exposes
            // the unpersisted entry. Only restore when no concurrent writer has
            // built on top of our mutation (detected via the version counter);
            // otherwise the newer state is left intact and stays consistent.
            let mut phrases = self.phrases.write();
            if self.phrase_version.load(Ordering::SeqCst) == my_version {
                *phrases = snapshot;
            }
            return Err(e);
        }
        Ok(())
    }

    pub fn get_phrases(&self, filter: Option<&str>, limit: usize) -> Vec<PhraseEntry> {
        let phrases = self.phrases.read();
        let mut results: Vec<PhraseEntry> = if let Some(f) = filter {
            let f_lower = f.to_lowercase();
            phrases
                .iter()
                .filter(|e| e.provider_text.to_lowercase().contains(&f_lower))
                .cloned()
                .collect()
        } else {
            phrases.clone()
        };

        results.sort_by_key(|b| std::cmp::Reverse(b.last_used));
        results.truncate(limit);
        results
    }

    /// Clone only the retained phrase with `id`, without sorting or cloning the
    /// whole list. Returns `None` when no retained entry matches (unknown or
    /// already evicted id). Used by replay so any of the 500 retained phrases
    /// can be replayed, not just the newest UI window.
    pub fn get_phrase_by_id(&self, id: &str) -> Option<PhraseEntry> {
        let phrases = self.phrases.read();
        phrases.iter().find(|e| e.id == id).cloned()
    }

    pub fn delete_phrase(&self, id: &str) -> Result<()> {
        let mut phrases = self.phrases.write();
        let snapshot = phrases.clone();
        phrases.retain(|e| e.id != id);

        let my_version = self.phrase_version.fetch_add(1, Ordering::SeqCst) + 1;
        drop(phrases);

        if let Err(e) = persist_phrases_current(&self.phrase_path, &self.phrases) {
            let mut phrases = self.phrases.write();
            if self.phrase_version.load(Ordering::SeqCst) == my_version {
                *phrases = snapshot;
            }
            return Err(e);
        }
        Ok(())
    }

    pub fn clear_phrases(&self) -> Result<()> {
        let mut phrases = self.phrases.write();
        let snapshot = phrases.clone();
        phrases.clear();

        let my_version = self.phrase_version.fetch_add(1, Ordering::SeqCst) + 1;
        drop(phrases);

        if let Err(e) = persist_phrases_current(&self.phrase_path, &self.phrases) {
            let mut phrases = self.phrases.write();
            if self.phrase_version.load(Ordering::SeqCst) == my_version {
                *phrases = snapshot;
            }
            return Err(e);
        }
        Ok(())
    }
}

/// Failure of a phrase-history write that ran on the blocking pool.
#[derive(Debug)]
pub(crate) enum HistoryWriteError {
    /// The write ran, but the persistence layer rejected it.
    Persist(anyhow::Error),
    /// The blocking task itself failed (panic or runtime shutdown).
    Join(tokio::task::JoinError),
}

impl std::fmt::Display for HistoryWriteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HistoryWriteError::Persist(error) => write!(f, "history persistence failed: {error}"),
            HistoryWriteError::Join(error) => write!(f, "history write task failed: {error}"),
        }
    }
}

/// Run a synchronous phrase-history write on the blocking pool.
///
/// Callers must own their manager handle (see
/// [`crate::editor::EditorService::history_handle`]) and must await this before
/// publishing the phrase event, so the persist-before-publish invariant holds
/// while no async worker is occupied by disk I/O.
pub(crate) async fn write_phrase_blocking<F>(write: F) -> Result<(), HistoryWriteError>
where
    F: FnOnce() -> Result<()> + Send + 'static,
{
    match tokio::task::spawn_blocking(write).await {
        Ok(result) => result.map_err(HistoryWriteError::Persist),
        Err(error) => Err(HistoryWriteError::Join(error)),
    }
}

pub fn history_paths() -> Result<(PathBuf, PathBuf, PathBuf)> {
    let dir = crate::paths::config_root()?;
    fs::create_dir_all(&dir).context("Failed to create ttsbard dir")?;
    Ok((
        dir.join("input_history.json"),
        dir.join("ngrams.json"),
        dir.join("phrase_history.json"),
    ))
}

const CACHE_NAMESPACE: uuid::Uuid = uuid::Uuid::from_bytes([
    0x63, 0x78, 0xb2, 0xe0, 0x1c, 0x4d, 0x4e, 0x8a, 0x9c, 0x3f, 0x7a, 0x2b, 0x1d, 0x5e, 0x6f, 0x0a,
]);

/// Versioned namespace for ALL Piper cache entries (ROADMAP-146 follow-up).
///
/// Every Piper mode is versioned relative to the pre-fix [`build_cache_key`]
/// identity: the phonemization fix restores clause punctuation into the
/// phoneme input, which changes the produced audio for both synthesis modes —
/// so no Piper entry produced before the fix is byte-compatible and none of
/// them may be reused. The mode and (in sentence mode) the effective extra
/// pause are hashed into the key: legacy entries ignore `pause_ms` exactly
/// like the runtime does, sentence entries with different pauses never
/// collide. Providers other than Piper keep the untouched [`build_cache_key`]
/// identity and continue to hit their existing cache files.
const PIPER_CACHE_NAMESPACE: uuid::Uuid = uuid::Uuid::from_bytes([
    0x3f, 0x51, 0xc4, 0x77, 0x8b, 0x2a, 0x4d, 0x96, 0xa7, 0x0e, 0x15, 0xd3, 0x9b, 0x6c, 0xf2, 0x41,
]);

/// Пользовательский override каталога аудио-кеша (`storage.audio_cache_dir`,
/// ROADMAP-117). Глобальное состояние — как и остальные владельцы путей:
/// hot-path чтения кеша не имеет доступа к SettingsManager.
static AUDIO_CACHE_DIR_OVERRIDE: OnceLock<RwLock<Option<PathBuf>>> = OnceLock::new();

fn audio_cache_dir_override() -> &'static RwLock<Option<PathBuf>> {
    AUDIO_CACHE_DIR_OVERRIDE.get_or_init(|| RwLock::new(None))
}

/// Используется ли дефолтный каталог аудио-кеша (без пользовательского пути).
pub(crate) fn audio_cache_dir_is_default() -> bool {
    audio_cache_dir_override().read().is_none()
}

/// Применить кастомный путь кеша из настроек. `None` сбрасывает override к
/// дефолту. Невалидный (несоздаваемый) путь игнорируется с warning: запуск не
/// блокируется, используется дефолт.
pub(crate) fn init_audio_cache_dir(custom: Option<&str>) {
    let Some(custom) = custom.map(str::trim).filter(|s| !s.is_empty()) else {
        *audio_cache_dir_override().write() = None;
        return;
    };
    let dir = PathBuf::from(custom);
    match fs::create_dir_all(&dir) {
        Ok(()) => *audio_cache_dir_override().write() = Some(dir),
        Err(e) => {
            tracing::warn!(
                dir = %crate::secret_log::safe_path_for_log(&dir),
                error = %e,
                "Configured audio cache dir unavailable; falling back to default"
            );
            *audio_cache_dir_override().write() = None;
        }
    }
}

/// Эффективный каталог аудио-кеша без создания на диске: пользовательский
/// override либо `<data_root>/audio_cache`.
pub(crate) fn resolved_audio_cache_dir() -> Result<PathBuf> {
    if let Some(dir) = audio_cache_dir_override().read().clone() {
        Ok(dir)
    } else {
        Ok(crate::paths::data_root()?.join("audio_cache"))
    }
}

/// Глобальный lock синхронизации чтения/записи аудио-кеша с переносом данных.
/// Чтение/запись кеша берут read-guard; перенос данных берёт write-guard на всё
/// время критической секции (snapshot → copy → cleanup), чтобы фоновые записи
/// кеша не могли создать/изменить файл в источнике во время переноса.
pub(crate) fn cache_io_lock() -> &'static parking_lot::RwLock<()> {
    static CACHE_IO_LOCK: OnceLock<parking_lot::RwLock<()>> = OnceLock::new();
    CACHE_IO_LOCK.get_or_init(|| parking_lot::RwLock::new(()))
}

pub fn cache_dir_path() -> Result<PathBuf> {
    let dir = match audio_cache_dir_override().read().clone() {
        Some(dir) => dir,
        None => crate::paths::local_root()?.join("audio_cache"),
    };
    fs::create_dir_all(&dir).context("Failed to create audio_cache dir")?;
    Ok(dir)
}

/// Одноразовый перенос legacy-кеша из Roaming (`<config_root>/audio_cache`)
/// в текущий корень (ROADMAP-117).
///
/// Возвращает `true`, только если перенос можно считать завершённым:
/// legacy-каталог отсутствует либо все его `*.wav` перенесены и каталог удалён.
/// Ошибки файловой системы, оставшиеся файлы (занятые `*.wav`, не-wav, вложенные
/// каталоги) или равенство `legacy == target` дают `false` — маркер не ставится
/// и попытка повторяется на следующем старте.
pub(crate) fn migrate_legacy_audio_cache() -> bool {
    let Ok(config_root) = crate::paths::config_root() else {
        return false;
    };
    let legacy = config_root.join("audio_cache");
    let target = match cache_dir_path() {
        Ok(dir) => dir,
        Err(e) => {
            tracing::warn!(error = %e, "Legacy audio cache migration skipped: no cache dir");
            return false;
        }
    };
    migrate_legacy_wav_files(&legacy, &target)
}

/// Перенести только `*.wav` файлы из legacy-каталога в `target` и удалить
/// `legacy`, если он опустел (ROADMAP-117, одноразовая стартовая миграция).
///
/// В отличие от [`migrate_cache_dir`] (смена пути кеша пользователем) не трогает
/// не-wav файлы и не переносит их: они остаются на месте, поэтому каталог не
/// удаляется и миграция не считается завершённой. Возвращает `true`, когда
/// legacy-каталог отсутствует или после переноса удалён.
fn migrate_legacy_wav_files(legacy: &Path, target: &Path) -> bool {
    if legacy == target {
        return false;
    }
    let metadata = match fs::symlink_metadata(legacy) {
        Ok(metadata) => metadata,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            // On Windows a regular file in an ancestor path also reports
            // NotFound (ERROR_PATH_NOT_FOUND). Confirm the parent is a real
            // directory before treating the legacy directory as gone.
            return legacy
                .parent()
                .map(|parent| fs::metadata(parent).map(|m| m.is_dir()).unwrap_or(true))
                .unwrap_or(true);
        }
        Err(e) => {
            tracing::warn!(
                dir = %crate::secret_log::safe_path_for_log(legacy),
                error = %e,
                "Legacy audio cache metadata unavailable; migration incomplete"
            );
            return false;
        }
    };
    if !metadata.is_dir() {
        return false;
    }
    let entries = match fs::read_dir(legacy) {
        Ok(entries) => entries,
        Err(e) => {
            tracing::warn!(
                dir = %crate::secret_log::safe_path_for_log(legacy),
                error = %e,
                "Failed to read legacy audio cache"
            );
            return false;
        }
    };
    let mut moved = 0u32;
    let mut skipped = 0u32;
    for entry in entries.flatten() {
        let from = entry.path();
        if !from.is_file() {
            continue;
        }
        let Some(name) = from.file_name().map(std::ffi::OsStr::to_os_string) else {
            continue;
        };
        if !name
            .to_string_lossy()
            .to_ascii_lowercase()
            .ends_with(".wav")
        {
            continue;
        }
        let to = target.join(&name);
        let result = if to.exists() {
            // Одинаковый cache_key => то же содержимое; источник лишний.
            fs::remove_file(&from)
        } else {
            // rename падает между томами — запасной путь copy + remove.
            fs::rename(&from, &to)
                .or_else(|_| fs::copy(&from, &to).and_then(|_| fs::remove_file(&from)))
        };
        match result {
            Ok(()) => moved += 1,
            Err(_) => skipped += 1,
        }
    }
    match fs::remove_dir(legacy) {
        Ok(()) => {
            tracing::info!(moved, "Migrated legacy audio cache out of Roaming");
            true
        }
        Err(_) => {
            if moved > 0 || skipped > 0 {
                tracing::warn!(
                    skipped,
                    "Legacy audio cache partially migrated; remaining files retry on next start"
                );
            }
            false
        }
    }
}

/// Перенести файлы из `legacy` в `target` и удалить `legacy`, если опустела.
/// Явные пути — для тестируемости и переиспользования сменой пути в UI;
/// пары файлов с одинаковым cache_key дедуплицируются (источник удаляется,
/// содержимое идентично).
///
/// Легаси-миграция сохранена только для тестов/истории; команды UI используют
/// безопасный перенос в `storage_transfer` (copy-then-switch без удаления
/// источника при неудаче).
#[allow(dead_code)]
pub(crate) fn migrate_cache_dir(legacy: &Path, target: &Path) {
    if !legacy.is_dir() || legacy == target {
        return;
    }
    let entries = match fs::read_dir(legacy) {
        Ok(entries) => entries,
        Err(e) => {
            tracing::warn!(
                dir = %crate::secret_log::safe_path_for_log(legacy),
                error = %e,
                "Failed to read legacy audio cache"
            );
            return;
        }
    };
    let mut moved = 0u32;
    let mut skipped = 0u32;
    for entry in entries.flatten() {
        let from = entry.path();
        if !from.is_file() {
            continue;
        }
        let Some(name) = from.file_name().map(std::ffi::OsStr::to_os_string) else {
            continue;
        };
        let to = target.join(name);
        let result = if to.exists() {
            // Одинаковый cache_key => то же содержимое; источник лишний.
            fs::remove_file(&from)
        } else {
            // rename падает между томами — запасной путь copy + remove.
            fs::rename(&from, &to)
                .or_else(|_| fs::copy(&from, &to).and_then(|_| fs::remove_file(&from)))
        };
        match result {
            Ok(()) => moved += 1,
            Err(_) => skipped += 1,
        }
    }
    match fs::remove_dir(legacy) {
        Ok(()) => tracing::info!(moved, "Migrated legacy audio cache out of Roaming"),
        Err(_) if moved > 0 || skipped > 0 => tracing::warn!(
            skipped,
            "Legacy audio cache partially migrated; remaining files retry on next start"
        ),
        _ => {}
    }
}

pub fn build_cache_key(
    provider_text: &str,
    provider: &str,
    voice: &str,
    effects_fingerprint: u64,
) -> String {
    let combined = format!(
        "{}|{}|{}|{:x}",
        provider_text.trim().to_lowercase(),
        provider.to_lowercase(),
        voice.to_lowercase(),
        effects_fingerprint
    );
    uuid::Uuid::new_v5(&CACHE_NAMESPACE, combined.as_bytes()).to_string()
}

/// Cache key for Piper synthesis that versions the synthesis pipeline and
/// distinguishes the settings which change the produced audio (ROADMAP-146
/// follow-up, TASK-147 v3).
///
/// Both modes hash into the versioned [`PIPER_CACHE_NAMESPACE`], so any Piper
/// key differs from its pre-fix [`build_cache_key`] counterpart:
///
/// - `piper-v3` (TASK-147): keeps the letter case of `provider_text`. Case
///   changes the audio — native eSpeak splits clauses at an uppercase letter
///   after a period and the runtime pre-split follows the same shape — so
///   `как` and `Как` must never share an entry. The version bump also covers
///   the espeak-rs pin move (published wrapper restores consumed clause
///   punctuation) and the runtime sentence pre-split; all three change the
///   produced audio of either mode.
/// - Sentence mode (`sentence_split == true`): the effective extra pause is
///   part of the audio identity and is hashed in.
/// - Legacy mode (`sentence_split == false`): `pause_ms` is ignored by the
///   runtime, so it is NOT hashed — legacy entries with different stored
///   pauses share one entry.
///
/// `provider` and `voice` stay case-insensitive: they are identifiers, not
/// synthesis input. Providers other than Piper never call this function and
/// keep the plain [`build_cache_key`] identity.
pub fn build_piper_cache_key(
    provider_text: &str,
    provider: &str,
    voice: &str,
    effects_fingerprint: u64,
    sentence_split: bool,
    pause_ms: u32,
) -> String {
    let mode = if sentence_split {
        format!("sentence|{pause_ms}")
    } else {
        "legacy".to_string()
    };
    let combined = format!(
        "piper-v3|{mode}|{}|{}|{}|{:x}",
        provider_text.trim(),
        provider.to_lowercase(),
        voice.to_lowercase(),
        effects_fingerprint
    );
    uuid::Uuid::new_v5(&PIPER_CACHE_NAMESPACE, combined.as_bytes()).to_string()
}

pub fn get_cache_file_path(cache_key: &str) -> Result<PathBuf> {
    if uuid::Uuid::parse_str(cache_key).is_err() {
        anyhow::bail!("CacheMiss");
    }
    let dir = cache_dir_path()?;
    Ok(dir.join(format!("{}.wav", cache_key)))
}

pub fn save_audio_cache(cache_key: &str, pcm: &crate::audio::AudioPcm) -> Result<()> {
    let _guard = cache_io_lock().read();
    let wav_bytes = crate::audio::effects::encode_wav(&pcm.samples, pcm.sample_rate, pcm.channels)
        .map_err(|e| anyhow::anyhow!("Failed to encode cache WAV: {}", e))?;
    let path = get_cache_file_path(cache_key)?;
    replace_file_atomically(&path, &wav_bytes).with_context(|| "Failed to write audio cache")?;
    Ok(())
}

pub fn read_audio_cache(cache_key: &str) -> Result<crate::audio::AudioPcm> {
    let _guard = cache_io_lock().read();
    let path = get_cache_file_path(cache_key)?;
    if !path.exists() {
        anyhow::bail!("CacheMiss");
    }
    let file_data =
        fs::read(&path).map_err(|e| anyhow::anyhow!("Failed to read cache file: {}", e))?;
    crate::audio::decode_audio(&file_data)
        .map_err(|e| anyhow::anyhow!("Failed to decode cached audio: {}", e))
}

pub fn compute_effects_fingerprint(
    effects: &crate::config::AudioEffectsSettings,
    dsp: &crate::config::DspSettings,
) -> u64 {
    let mut hasher = DefaultHasher::new();
    effects.enabled.hash(&mut hasher);
    effects.pitch.hash(&mut hasher);
    effects.speed.hash(&mut hasher);
    effects.volume.hash(&mut hasher);
    effects.enhance_enabled.hash(&mut hasher);
    effects.enhance_atten_db.to_bits().hash(&mut hasher);
    effects.formant_preserved.hash(&mut hasher);
    effects.boundary_cleanup_enabled.hash(&mut hasher);
    dsp.eq.enabled.hash(&mut hasher);
    dsp.compressor.enabled.hash(&mut hasher);
    dsp.limiter.enabled.hash(&mut hasher);
    dsp.eq.bands.iter().for_each(|b| {
        b.enabled.hash(&mut hasher);
        b.frequency_hz.to_bits().hash(&mut hasher);
        b.gain_db.to_bits().hash(&mut hasher);
        b.q.to_bits().hash(&mut hasher);
    });
    dsp.compressor.threshold_db.to_bits().hash(&mut hasher);
    dsp.compressor.ratio.to_bits().hash(&mut hasher);
    dsp.compressor.attack_ms.to_bits().hash(&mut hasher);
    dsp.compressor.release_ms.to_bits().hash(&mut hasher);
    dsp.compressor.knee_db.to_bits().hash(&mut hasher);
    dsp.compressor.makeup_db.to_bits().hash(&mut hasher);
    dsp.limiter.ceiling_db.to_bits().hash(&mut hasher);
    dsp.limiter.release_ms.to_bits().hash(&mut hasher);
    hasher.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn manager_in_tmp() -> (HistoryManager, PathBuf, PathBuf, PathBuf) {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::SeqCst);
        let dir =
            std::env::temp_dir().join(format!("ttsbard-history-test-{}-{}", std::process::id(), n));
        fs::create_dir_all(&dir).unwrap();
        let p1 = dir.join("input_history.json");
        let p2 = dir.join("ngrams.json");
        let p3 = dir.join("phrase_history.json");
        (
            HistoryManager::new(p1.clone(), p2.clone(), p3.clone()),
            p1,
            p2,
            p3,
        )
    }

    /// Seed the in-memory phrase list directly with `count` deterministic
    /// entries (ascending `last_used`), avoiding one fsync-heavy persist per
    /// entry so retention/lookup tests stay fast and deterministic.
    fn seed_phrases(mgr: &HistoryManager, count: usize) {
        let mut phrases = mgr.phrases.write();
        phrases.clear();
        for i in 0..count {
            phrases.push(PhraseEntry {
                id: format!("seed-{}", i),
                provider_text: format!("seed phrase {}", i),
                insert_text: format!("seed phrase {}", i),
                count: 1,
                last_used: i as i64,
                provider: "silero".to_string(),
                voice: "ru_v3".to_string(),
                cache_key: format!("seed-key-{}", i),
            });
        }
    }

    #[test]
    fn test_concurrent_phrase_recording() {
        let (mgr, p1, p2, p3) = manager_in_tmp();
        let mgr_arc = std::sync::Arc::new(mgr);
        let mut threads = vec![];

        for i in 0..20 {
            let mgr_clone = std::sync::Arc::clone(&mgr_arc);
            threads.push(std::thread::spawn(move || {
                mgr_clone
                    .record_phrase(&format!("test phrase {}", i))
                    .unwrap();
            }));
        }

        for t in threads {
            t.join().unwrap();
        }

        let content = fs::read_to_string(&p3).unwrap();
        let loaded: Vec<PhraseEntry> = serde_json::from_str(&content).unwrap();

        assert_eq!(loaded.len(), 20);

        let _ = fs::remove_file(&p1);
        let _ = fs::remove_file(&p2);
        let _ = fs::remove_file(&p3);
    }

    #[test]
    fn test_old_json_deserialization() {
        let old_json = r#"[
            {"id": "abc-123", "text": "hello world", "count": 5, "last_used": 1700000000},
            {"id": "def-456", "text": "test phrase", "count": 2, "last_used": 1700000001}
        ]"#;
        let entries: Vec<PhraseEntry> = serde_json::from_str(old_json).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].id, "abc-123");
        assert_eq!(entries[0].provider_text, "hello world");
        assert_eq!(entries[0].insert_text, "hello world");
        assert_eq!(entries[0].provider, "");
        assert_eq!(entries[0].voice, "");
        assert_eq!(entries[0].cache_key, "");
        assert_eq!(entries[1].id, "def-456");
    }

    #[test]
    fn legacy_piper_text_strips_combining_acute() {
        let old_json = r#"[
            {"id": "piper-1", "text": "краси\u0301вая де\u0301вушка", "provider": "piper",
             "voice": "irina", "cache_key": "key", "count": 1, "last_used": 1}
        ]"#;
        let entries: Vec<PhraseEntry> = serde_json::from_str(old_json).unwrap();
        assert_eq!(entries[0].provider_text, "краси\u{0301}вая де\u{0301}вушка");
        assert_eq!(entries[0].insert_text, "красивая девушка");
    }

    #[test]
    fn legacy_silero_text_strips_stress_plus() {
        let old_json = r#"[
            {"id": "silero-1", "text": "зам+ок и м+ука C++", "provider": "silero",
             "voice": "", "cache_key": "key", "count": 1, "last_used": 1}
        ]"#;
        let entries: Vec<PhraseEntry> = serde_json::from_str(old_json).unwrap();
        assert_eq!(entries[0].provider_text, "зам+ок и м+ука C++");
        assert_eq!(entries[0].insert_text, "замок и мука C++");
    }

    #[test]
    fn legacy_plain_provider_text_unchanged() {
        let old_json = r#"[
            {"id": "openai-1", "text": "hello world", "provider": "openai",
             "voice": "alloy", "cache_key": "key", "count": 1, "last_used": 1}
        ]"#;
        let entries: Vec<PhraseEntry> = serde_json::from_str(old_json).unwrap();
        assert_eq!(entries[0].provider_text, "hello world");
        assert_eq!(entries[0].insert_text, "hello world");
    }

    #[test]
    fn legacy_unknown_provider_keeps_literal_plus() {
        let old_json = r#"[
            {"id": "custom-1", "text": "зам+ок и C++", "provider": "custom",
             "voice": "", "cache_key": "key", "count": 1, "last_used": 1}
        ]"#;
        let entries: Vec<PhraseEntry> = serde_json::from_str(old_json).unwrap();
        assert_eq!(entries[0].provider_text, "зам+ок и C++");
        assert_eq!(entries[0].insert_text, "зам+ок и C++");
    }

    #[test]
    fn new_json_keeps_explicit_representations() {
        let new_json = r#"[
            {"id": "piper-2", "provider_text": "краси\u0301вая", "insert_text": "красивая",
             "provider": "piper", "voice": "irina", "cache_key": "key",
             "count": 2, "last_used": 2}
        ]"#;
        let entries: Vec<PhraseEntry> = serde_json::from_str(new_json).unwrap();
        assert_eq!(entries[0].provider_text, "краси\u{0301}вая");
        assert_eq!(entries[0].insert_text, "красивая");
    }

    #[test]
    fn test_cache_key_separation() {
        let key1 = build_cache_key("hello", "openai", "alloy", 0);
        let key2 = build_cache_key("hello", "silero", "", 0);
        let key3 = build_cache_key("hello", "openai", "alloy", 1);
        let key4 = build_cache_key("world", "openai", "alloy", 0);

        assert_ne!(key1, key2);
        assert_ne!(key1, key3);
        assert_ne!(key1, key4);
    }

    #[test]
    fn test_cache_key_deterministic() {
        let key_a = build_cache_key("test text", "openai", "alloy", 42);
        let key_b = build_cache_key("test text", "openai", "alloy", 42);
        assert_eq!(key_a, key_b);
    }

    /// ROADMAP-146 follow-up: every Piper mode is versioned away from the
    /// pre-fix identity (the phonemization fix changes even legacy audio),
    /// sentence mode separates pause values, and legacy mode ignores the
    /// stored pause exactly like the runtime does.
    #[test]
    fn piper_cache_key_distinguishes_modes_and_settings() {
        let (text, provider, voice, fp) = ("привет мир", "piper", "local-piper:amy", 7u64);

        let pre_fix_key = build_cache_key(text, provider, voice, fp);
        let legacy_pause_0 = build_piper_cache_key(text, provider, voice, fp, false, 0);
        let legacy_pause_500 = build_piper_cache_key(text, provider, voice, fp, false, 500);
        assert_eq!(
            legacy_pause_0, legacy_pause_500,
            "pause is ignored in legacy mode, so stored value must not split entries"
        );
        assert_ne!(
            legacy_pause_0, pre_fix_key,
            "post-fix legacy audio differs (punctuation restored), so it must not \
             reuse a pre-fix cache entry"
        );

        let sentence_0 = build_piper_cache_key(text, provider, voice, fp, true, 0);
        let sentence_500 = build_piper_cache_key(text, provider, voice, fp, true, 500);
        assert_ne!(
            sentence_0, sentence_500,
            "sentence mode audio differs between pause values"
        );
        assert_ne!(
            sentence_0, legacy_pause_0,
            "sentence mode must never reuse a legacy entry"
        );
        assert_ne!(
            sentence_500, legacy_pause_500,
            "sentence mode must never reuse a legacy entry"
        );
        assert_ne!(
            sentence_0, pre_fix_key,
            "sentence mode must never reuse a pre-fix entry"
        );
        assert_eq!(
            build_piper_cache_key(text, provider, voice, fp, true, 0),
            sentence_0,
            "identical settings produce a deterministic key"
        );

        // Same text/model under OpenAI keeps the untouched legacy identity.
        let openai_key = build_cache_key(text, "openai", "alloy", fp);
        assert_ne!(openai_key, sentence_0);
        assert_eq!(openai_key, build_cache_key(text, "openai", "alloy", fp));
    }

    /// TASK-147 (v3): the letter case of `provider_text` is part of the
    /// audio identity — case changes clause boundaries (uppercase after a
    /// period) and the runtime pre-split — so `как`/`Как` must never share
    /// an entry. Identifiers (provider/voice) stay case-insensitive.
    #[test]
    fn piper_cache_key_preserves_provider_text_case() {
        let provider = "piper";
        let voice = "local-piper:amy";
        let fp = 3u64;

        let lower = build_piper_cache_key(
            "гномы любят хлеб и елки. как же палки копалки",
            provider,
            voice,
            fp,
            true,
            200,
        );
        let upper = build_piper_cache_key(
            "гномы любят хлеб и елки. Как же палки копалки",
            provider,
            voice,
            fp,
            true,
            200,
        );
        assert_ne!(
            lower, upper,
            "the only difference is `как`/`Как`, and case changes the audio"
        );

        // Trim still applies: surrounding whitespace is not audio identity.
        assert_eq!(
            build_piper_cache_key("  один два  ", provider, voice, fp, false, 0),
            build_piper_cache_key("один два", provider, voice, fp, false, 0),
        );

        // Provider/voice identifiers stay case-insensitive.
        assert_eq!(
            build_piper_cache_key("текст", "Piper", "LOCAL-PIPER:Amy", fp, true, 0),
            build_piper_cache_key("текст", "piper", "local-piper:amy", fp, true, 0),
        );
    }

    /// TASK-147 (v3): every v3 key differs from the old v2 algorithm on the
    /// SAME text (including the same lowercased string the v2 builder would
    /// have produced) and the same settings, so no v2 cache entry can ever
    /// satisfy a v3 lookup.
    #[test]
    fn piper_cache_key_v3_differs_from_old_v2_algorithm() {
        let (text, provider, voice, fp) = ("Тестовый текст", "piper", "local-piper:amy", 9u64);

        // The retired v2 algorithm (baseline-files/src-tauri/src/history.rs:932):
        // sentence mode built `mode = "sentence|{pause_ms}"` first, so the
        // pause field sits between `sentence` and the text; legacy mode had
        // no pause field. Lowercased provider_text, "piper-v2".
        let v2_sentence = uuid::Uuid::new_v5(
            &PIPER_CACHE_NAMESPACE,
            format!(
                "piper-v2|sentence|{}|{}|{}|{}|{:x}",
                200,
                text.trim().to_lowercase(),
                provider.to_lowercase(),
                voice.to_lowercase(),
                fp
            )
            .as_bytes(),
        )
        .to_string();
        let v2_legacy = uuid::Uuid::new_v5(
            &PIPER_CACHE_NAMESPACE,
            format!(
                "piper-v2|legacy|{}|{}|{}|{:x}",
                text.trim().to_lowercase(),
                provider.to_lowercase(),
                voice.to_lowercase(),
                fp
            )
            .as_bytes(),
        )
        .to_string();

        let v3_sentence = build_piper_cache_key(text, provider, voice, fp, true, 200);
        let v3_legacy = build_piper_cache_key(text, provider, voice, fp, false, 0);
        assert_ne!(
            v3_sentence, v2_sentence,
            "sentence v3 must miss every v2 entry"
        );
        assert_ne!(v3_legacy, v2_legacy, "legacy v3 must miss every v2 entry");
        assert_ne!(v3_sentence, v2_legacy);
        assert_ne!(v3_legacy, v2_sentence);
        // Case alone no longer collapses entries in either mode: the v2
        // builder produced ONE key for `текст`/`Текст`, v3 produces two.
        assert_eq!(
            v2_sentence,
            uuid::Uuid::new_v5(
                &PIPER_CACHE_NAMESPACE,
                format!(
                    "piper-v2|sentence|{}|{}|{}|{}|{:x}",
                    200, "тестовый текст", provider, voice, fp
                )
                .as_bytes()
            )
            .to_string(),
            "v2 collapsed the case difference by construction"
        );
        assert_ne!(
            v3_sentence,
            build_piper_cache_key("тестовый текст", provider, voice, fp, true, 200),
        );
        assert_ne!(
            build_piper_cache_key("текст", provider, voice, fp, false, 0),
            build_piper_cache_key("Текст", provider, voice, fp, false, 0),
            "case distinction holds in legacy mode too"
        );
        // Same text, sentence mode: the effective pause is part of the v3
        // audio identity, so 0 ms and 200 ms must not share an entry.
        assert_ne!(
            build_piper_cache_key(text, provider, voice, fp, true, 0),
            build_piper_cache_key(text, provider, voice, fp, true, 200),
            "same-text sentence keys must distinguish the effective pause"
        );
    }

    /// Non-Piper providers keep byte-identical keys: the Piper-only builder
    /// must not leak into the generic identity.
    #[test]
    fn piper_keys_are_valid_uuids_and_distinguish_text() {
        let text = "Первое предложение. Второе предложение.";
        let sentence = build_piper_cache_key(text, "piper", "local-piper:amy", 0, true, 0);
        let sentence_other_text =
            build_piper_cache_key("другой текст", "piper", "local-piper:amy", 0, true, 0);
        assert_ne!(sentence, sentence_other_text);

        // Every key stays a valid UUID so cache file lookup keeps working.
        for key in [sentence, sentence_other_text] {
            uuid::Uuid::parse_str(&key).expect("piper cache key must be a UUID");
        }
    }

    #[test]
    fn test_cache_write_read_roundtrip() {
        let pcm = crate::audio::AudioPcm::new(vec![0.0f32; 4800], 48000, 1).unwrap();

        let key = build_cache_key("roundtrip test", "openai", "alloy", 0);
        save_audio_cache(&key, &pcm).unwrap();

        let decoded = read_audio_cache(&key).unwrap();
        assert_eq!(decoded.sample_rate, 48000);
        assert_eq!(decoded.channels, 1);
        assert_eq!(decoded.samples.len(), 4800);

        let path = get_cache_file_path(&key).unwrap();
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn test_missing_cache_error() {
        let result = read_audio_cache("nonexistent-key-00000000-0000-0000-0000-000000000000");
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("CacheMiss") || err.contains("Failed to read cache file"),
            "Expected CacheMiss error, got: {}",
            err
        );
    }

    #[test]
    fn test_record_phrase_with_meta_dedup_different_providers() {
        let (mgr, p1, p2, p3) = manager_in_tmp();

        mgr.record_phrase_with_meta("hello world", "hello world", "openai", "alloy", "key-1")
            .unwrap();
        mgr.record_phrase_with_meta("hello world", "hello world", "silero", "voice-2", "key-2")
            .unwrap();
        mgr.record_phrase_with_meta("hello world", "hello world", "openai", "alloy", "key-1")
            .unwrap();

        let phrases = mgr.get_phrases(None, 100);
        assert_eq!(
            phrases.len(),
            2,
            "Different providers should create separate entries, same provider+voice should dedup"
        );

        let openai_entry = phrases.iter().find(|e| e.provider == "openai").unwrap();
        assert_eq!(openai_entry.voice, "alloy");
        assert_eq!(openai_entry.count, 2);

        let silero_entry = phrases.iter().find(|e| e.provider == "silero").unwrap();
        assert_eq!(silero_entry.voice, "voice-2");
        assert_eq!(silero_entry.count, 1);

        let _ = fs::remove_file(&p1);
        let _ = fs::remove_file(&p2);
        let _ = fs::remove_file(&p3);
    }

    #[test]
    fn test_record_phrase_backward_compat_dedup() {
        let (mgr, p1, p2, p3) = manager_in_tmp();

        mgr.record_phrase("test phrase").unwrap();
        mgr.record_phrase("test phrase").unwrap();

        let phrases = mgr.get_phrases(None, 100);
        assert_eq!(phrases.len(), 1);
        assert_eq!(phrases[0].count, 2);
        assert_eq!(phrases[0].provider, "");
        assert_eq!(phrases[0].voice, "");
        assert_eq!(phrases[0].cache_key, "");

        let _ = fs::remove_file(&p1);
        let _ = fs::remove_file(&p2);
        let _ = fs::remove_file(&p3);
    }

    #[test]
    fn retention_evicts_oldest_phrase_after_500() {
        let (mgr, p1, p2, p3) = manager_in_tmp();
        seed_phrases(&mgr, PHRASE_HISTORY_SIZE);
        assert_eq!(mgr.get_phrases(None, usize::MAX).len(), PHRASE_HISTORY_SIZE);

        // One more distinct phrase pushes the list to 501 and triggers eviction
        // of the entry with the smallest `last_used` (seed-0).
        mgr.record_phrase("newest phrase").unwrap();

        let all = mgr.get_phrases(None, usize::MAX);
        assert_eq!(
            all.len(),
            PHRASE_HISTORY_SIZE,
            "retention must cap the list at {PHRASE_HISTORY_SIZE}"
        );
        assert!(
            all.iter().any(|e| e.provider_text == "newest phrase"),
            "the just-recorded phrase must be retained"
        );
        assert!(
            !all.iter().any(|e| e.id == "seed-0"),
            "the oldest phrase must be evicted first"
        );
        assert!(
            all.iter().any(|e| e.id == "seed-1"),
            "only the single oldest phrase must be evicted"
        );

        let _ = fs::remove_file(&p1);
        let _ = fs::remove_file(&p2);
        let _ = fs::remove_file(&p3);
    }

    #[test]
    fn get_phrase_by_id_finds_retained_entry_outside_newest_200() {
        let (mgr, p1, p2, p3) = manager_in_tmp();
        seed_phrases(&mgr, PHRASE_HISTORY_SIZE);

        // seed-10 is an old retained entry: outside the newest 200 by
        // `last_used`, so the former `get_phrases(None, 200)` replay lookup
        // could never reach it.
        let found = mgr
            .get_phrase_by_id("seed-10")
            .expect("a retained id outside the newest 200 must be found");
        assert_eq!(found.provider_text, "seed phrase 10");
        assert_eq!(found.cache_key, "seed-key-10");

        let ui_window = mgr.get_phrases(None, 200);
        assert!(
            !ui_window.iter().any(|e| e.id == "seed-10"),
            "the UI window must not include the old entry (fixture sanity)"
        );

        let _ = fs::remove_file(&p1);
        let _ = fs::remove_file(&p2);
        let _ = fs::remove_file(&p3);
    }

    #[test]
    fn get_phrase_by_id_missing_returns_none() {
        let (mgr, p1, p2, p3) = manager_in_tmp();
        seed_phrases(&mgr, 3);

        assert!(mgr.get_phrase_by_id("does-not-exist").is_none());
        assert!(mgr.get_phrase_by_id("").is_none());

        let _ = fs::remove_file(&p1);
        let _ = fs::remove_file(&p2);
        let _ = fs::remove_file(&p3);
    }

    #[test]
    fn test_record_phrase_with_meta_same_provider_voice_dedup() {
        let (mgr, p1, p2, p3) = manager_in_tmp();

        mgr.record_phrase_with_meta("hello", "hello", "openai", "alloy", "k1")
            .unwrap();
        mgr.record_phrase_with_meta("hello", "hello", "openai", "alloy", "k1")
            .unwrap();
        mgr.record_phrase_with_meta("hello", "hello", "openai", "alloy", "k1")
            .unwrap();

        let phrases = mgr.get_phrases(None, 100);
        assert_eq!(phrases.len(), 1);
        assert_eq!(phrases[0].count, 3);
        assert_eq!(phrases[0].provider, "openai");
        assert_eq!(phrases[0].voice, "alloy");

        let _ = fs::remove_file(&p1);
        let _ = fs::remove_file(&p2);
        let _ = fs::remove_file(&p3);
    }

    #[test]
    fn record_phrase_with_meta_stores_both_representations() {
        let (mgr, p1, p2, p3) = manager_in_tmp();

        mgr.record_phrase_with_meta(
            "зам+ок и м+ука",
            "замок и мука",
            "silero",
            "voice-1",
            "key-x",
        )
        .unwrap();

        let phrases = mgr.get_phrases(None, 100);
        assert_eq!(phrases.len(), 1);
        assert_eq!(phrases[0].provider_text, "зам+ок и м+ука");
        assert_eq!(phrases[0].insert_text, "замок и мука");
        assert_eq!(phrases[0].provider, "silero");

        // Persisted JSON carries both explicit fields (no legacy `text`).
        let content = fs::read_to_string(&p3).unwrap();
        assert!(content.contains("provider_text"));
        assert!(content.contains("insert_text"));
        assert!(!content.contains("\"text\""));

        let _ = fs::remove_file(&p1);
        let _ = fs::remove_file(&p2);
        let _ = fs::remove_file(&p3);
    }

    #[test]
    fn test_effects_fingerprint_different() {
        let defaults = crate::config::AudioEffectsSettings::default();
        let dsp_defaults = crate::config::DspSettings::default();

        let mut alt = defaults.clone();
        alt.pitch = 5;

        let fp1 = compute_effects_fingerprint(&defaults, &dsp_defaults);
        let fp2 = compute_effects_fingerprint(&alt, &dsp_defaults);

        assert_ne!(fp1, fp2);
    }

    #[test]
    fn test_effects_fingerprint_same() {
        let a = crate::config::AudioEffectsSettings::default();
        let b = crate::config::AudioEffectsSettings::default();
        let dsp = crate::config::DspSettings::default();

        assert_eq!(
            compute_effects_fingerprint(&a, &dsp),
            compute_effects_fingerprint(&b, &dsp)
        );
    }

    #[test]
    fn test_cache_key_filename_safe() {
        let key = build_cache_key("hello world! @#$%", "notebook", "", 12345);
        assert!(!key.contains('/'));
        assert!(!key.contains('\\'));
        assert!(!key.contains(':'));
        assert!(!key.contains(' '));

        let path = get_cache_file_path(&key).unwrap();
        assert!(path
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .ends_with(".wav"));
    }

    #[test]
    fn test_record_phrase_meta_updates_existing_no_meta_entry() {
        let (mgr, p1, p2, p3) = manager_in_tmp();

        mgr.record_phrase("hello world").unwrap();
        mgr.record_phrase_with_meta("hello world", "hello world", "openai", "alloy", "cache-x")
            .unwrap();

        let phrases = mgr.get_phrases(None, 100);
        assert_eq!(phrases.len(), 2);
        let metadata_entry = phrases
            .iter()
            .find(|entry| entry.provider == "openai")
            .unwrap();
        assert_eq!(metadata_entry.voice, "alloy");
        assert_eq!(metadata_entry.cache_key, "cache-x");
        assert_eq!(metadata_entry.count, 1);

        let _ = fs::remove_file(&p1);
        let _ = fs::remove_file(&p2);
        let _ = fs::remove_file(&p3);
    }

    #[test]
    fn record_phrase_preserves_published_state_on_persistence_failure() {
        let (mgr, _p1, _p2, p3) = manager_in_tmp();

        mgr.record_phrase("kept phrase").unwrap();
        assert_eq!(mgr.get_phrases(None, 100).len(), 1);

        // Break persistence: replace the parent directory with a regular file so
        // the phrases temporary file can no longer be created.
        let parent = p3.parent().unwrap().to_path_buf();
        fs::remove_dir_all(&parent).unwrap();
        fs::write(&parent, "not a directory").unwrap();

        let result = mgr.record_phrase("lost phrase");
        assert!(
            result.is_err(),
            "record_phrase must fail when persistence is broken"
        );

        let phrases = mgr.get_phrases(None, 100);
        assert_eq!(phrases.len(), 1);
        assert_eq!(phrases[0].provider_text, "kept phrase");

        let _ = fs::remove_file(&parent);
    }

    #[test]
    fn record_text_returns_err_and_keeps_memory_consistent_on_persistence_failure() {
        let (mgr, p1, _p2, _p3) = manager_in_tmp();

        mgr.record_text("kept token").unwrap();

        // Break persistence: replace the parent directory with a regular file so
        // the history temporary file can no longer be created.
        let parent = p1.parent().unwrap().to_path_buf();
        fs::remove_dir_all(&parent).unwrap();
        fs::write(&parent, "not a directory").unwrap();

        let result = mgr.record_text("another token");
        assert!(
            result.is_err(),
            "record_text must fail when persistence is broken"
        );

        // Publish-immediately semantics (documented in record_text): the write
        // failure returns Err but the in-memory state stays internally
        // consistent — queries keep working and retain the recorded tokens.
        let suggestions = mgr.suggest("another", 10);
        assert!(
            suggestions.iter().any(|e| e.word == "another"),
            "in-memory history must remain queryable after a failed write"
        );
        let suggestions = mgr.suggest("kept", 10);
        assert!(suggestions.iter().any(|e| e.word == "kept"));

        let _ = fs::remove_file(&parent);
    }

    // ── blocking write seam ──

    #[tokio::test]
    async fn phrase_write_runs_off_the_async_worker_thread() {
        let caller = std::thread::current().id();
        let (thread_tx, thread_rx) = std::sync::mpsc::channel();

        write_phrase_blocking(move || {
            let _ = thread_tx.send(std::thread::current().id());
            Ok(())
        })
        .await
        .expect("isolated write must succeed");

        let write_thread = thread_rx.recv().expect("write must run");
        assert_ne!(
            caller, write_thread,
            "phrase history I/O must not run on the async worker thread"
        );
    }

    /// A deliberately delayed write must not stall other tasks on the runtime:
    /// the caller only resumes once the blocking stage is released.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn phrase_write_keeps_the_runtime_responsive_while_io_is_delayed() {
        use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
        use std::sync::mpsc;
        use std::sync::Arc;
        use std::time::Duration;

        let (entered_tx, entered_rx) = mpsc::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();

        let write = tokio::spawn(write_phrase_blocking(move || {
            let _ = entered_tx.send(());
            let _ = release_rx.recv();
            Ok(())
        }));

        tokio::task::spawn_blocking(move || entered_rx.recv())
            .await
            .expect("observer must not panic")
            .expect("blocking write must start");

        let ticks = Arc::new(AtomicUsize::new(0));
        let ticker = tokio::spawn({
            let ticks = Arc::clone(&ticks);
            async move {
                for _ in 0..3 {
                    tokio::task::yield_now().await;
                    ticks.fetch_add(1, AtomicOrdering::SeqCst);
                }
            }
        });
        tokio::time::timeout(Duration::from_secs(5), ticker)
            .await
            .expect("runtime must keep running while the history write is parked")
            .unwrap();
        assert_eq!(ticks.load(AtomicOrdering::SeqCst), 3);

        release_tx.send(()).expect("release the parked write");
        write.await.expect("write task").expect("write succeeds");
    }

    #[tokio::test]
    async fn phrase_write_reports_persist_error_for_broken_storage() {
        let (mgr, _p1, _p2, p3) = manager_in_tmp();
        let mgr = std::sync::Arc::new(mgr);
        mgr.record_phrase("kept phrase").unwrap();

        // Break persistence: the phrase file can no longer be replaced.
        let parent = p3.parent().unwrap().to_path_buf();
        fs::remove_dir_all(&parent).unwrap();
        fs::write(&parent, "not a directory").unwrap();

        let write_mgr = std::sync::Arc::clone(&mgr);
        let error = write_phrase_blocking(move || write_mgr.record_phrase("lost phrase"))
            .await
            .expect_err("broken storage must surface as an error");

        match error {
            HistoryWriteError::Persist(error) => assert!(
                error.to_string().to_lowercase().contains("persist"),
                "unexpected persistence error: {error}"
            ),
            other => panic!("expected a persistence error, got {other:?}"),
        }

        // The failed write must not publish the unpersisted phrase.
        let phrases = mgr.get_phrases(None, 100);
        assert_eq!(phrases.len(), 1);
        assert_eq!(phrases[0].provider_text, "kept phrase");

        let _ = fs::remove_file(&parent);
    }

    #[tokio::test]
    async fn phrase_write_reports_panicking_task_as_join_error() {
        let error = write_phrase_blocking(|| panic!("intentional panic in history write"))
            .await
            .expect_err("panicking write must surface as an error");

        match error {
            HistoryWriteError::Join(error) => assert!(error.is_panic()),
            other => panic!("expected a join error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn phrase_write_persists_before_publishing() {
        let (mgr, _p1, _p2, p3) = manager_in_tmp();
        let mgr = std::sync::Arc::new(mgr);

        let write_mgr = std::sync::Arc::clone(&mgr);
        write_phrase_blocking(move || write_mgr.record_phrase("ordered phrase"))
            .await
            .expect("write must succeed");

        // The await is the publication barrier: memory and disk already agree.
        let phrases = mgr.get_phrases(None, 100);
        assert_eq!(phrases.len(), 1);
        assert_eq!(phrases[0].provider_text, "ordered phrase");

        let on_disk = fs::read_to_string(&p3).unwrap();
        assert!(
            on_disk.contains("ordered phrase"),
            "phrase must be persisted when the write await returns"
        );
    }

    #[test]
    fn migrate_cache_dir_moves_files_and_removes_legacy() {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::SeqCst);
        let base =
            std::env::temp_dir().join(format!("ttsbard-hist-migrate-{}-{}", std::process::id(), n));
        let legacy = base.join("legacy");
        let target = base.join("target");
        fs::create_dir_all(&legacy).unwrap();
        fs::create_dir_all(&target).unwrap();
        fs::write(legacy.join("a.wav"), b"x").unwrap();
        fs::write(target.join("b.wav"), b"y").unwrap();
        fs::write(legacy.join("b.wav"), b"y").unwrap();

        migrate_cache_dir(&legacy, &target);

        assert!(target.join("a.wav").exists());
        assert!(target.join("b.wav").exists());
        assert!(!legacy.exists(), "emptied legacy dir must be removed");

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn migrate_cache_dir_missing_legacy_is_noop() {
        migrate_cache_dir(
            Path::new("Z:/ttsbard-missing-legacy"),
            Path::new("Z:/ttsbard-missing-target"),
        );
    }

    #[test]
    fn migrate_legacy_wav_files_missing_legacy_completes() {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::SeqCst);
        let base = std::env::temp_dir().join(format!(
            "ttsbard-hist-legacy-missing-{}-{}",
            std::process::id(),
            n
        ));
        let legacy = base.join("legacy");
        let target = base.join("target");
        fs::create_dir_all(&target).unwrap();

        assert!(migrate_legacy_wav_files(&legacy, &target));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn migrate_legacy_wav_files_complete_moves_wavs_and_removes_legacy() {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::SeqCst);
        let base = std::env::temp_dir().join(format!(
            "ttsbard-hist-legacy-complete-{}-{}",
            std::process::id(),
            n
        ));
        let legacy = base.join("legacy");
        let target = base.join("target");
        fs::create_dir_all(&legacy).unwrap();
        fs::create_dir_all(&target).unwrap();
        fs::write(legacy.join("a.wav"), b"a").unwrap();
        fs::write(legacy.join("b.wav"), b"b").unwrap();

        assert!(migrate_legacy_wav_files(&legacy, &target));

        assert!(target.join("a.wav").exists());
        assert!(target.join("b.wav").exists());
        assert!(!legacy.exists(), "emptied legacy dir must be removed");

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn migrate_legacy_wav_files_partial_nested_dir_incomplete() {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::SeqCst);
        let base = std::env::temp_dir().join(format!(
            "ttsbard-hist-legacy-partial-{}-{}",
            std::process::id(),
            n
        ));
        let legacy = base.join("legacy");
        let target = base.join("target");
        fs::create_dir_all(legacy.join("nested")).unwrap();
        fs::create_dir_all(&target).unwrap();
        fs::write(legacy.join("a.wav"), b"a").unwrap();
        fs::write(legacy.join("nested").join("keep.wav"), b"keep").unwrap();

        assert!(!migrate_legacy_wav_files(&legacy, &target));

        assert!(target.join("a.wav").exists(), "top-level wav must be moved");
        assert!(legacy.exists(), "legacy dir with nested dir must remain");
        assert!(
            legacy.join("nested").join("keep.wav").exists(),
            "nested files must not be touched"
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn migrate_legacy_wav_files_leaves_non_wav_files() {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::SeqCst);
        let base = std::env::temp_dir().join(format!(
            "ttsbard-hist-legacy-nonwav-{}-{}",
            std::process::id(),
            n
        ));
        let legacy = base.join("legacy");
        let target = base.join("target");
        fs::create_dir_all(&legacy).unwrap();
        fs::create_dir_all(&target).unwrap();
        fs::write(legacy.join("notes.txt"), b"txt").unwrap();
        fs::write(legacy.join("a.wav"), b"a").unwrap();

        assert!(!migrate_legacy_wav_files(&legacy, &target));

        assert!(target.join("a.wav").exists(), "wav must be moved");
        assert!(
            legacy.join("notes.txt").exists(),
            "unexpected files must not be deleted"
        );
        assert!(legacy.exists(), "legacy dir still holds notes.txt");

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn migrate_legacy_wav_files_parent_is_file_incomplete() {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::SeqCst);
        let base = std::env::temp_dir().join(format!(
            "ttsbard-hist-legacy-parent-file-{}-{}",
            std::process::id(),
            n
        ));
        fs::write(&base, "not a directory").unwrap();
        let legacy = base.join("audio_cache");
        let target = base.join("target");

        // A regular file in the path makes `symlink_metadata` fail. The error
        // kind is platform-dependent (NotADirectory on Unix, NotFound on
        // Windows), but the migration must never report completion.
        assert!(fs::symlink_metadata(&legacy).is_err());
        assert!(
            !migrate_legacy_wav_files(&legacy, &target),
            "a legacy path under a regular file must not report completion"
        );

        let _ = fs::remove_file(&base);
    }

    #[test]
    fn migrate_legacy_wav_files_same_source_target_incomplete() {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::SeqCst);
        let base = std::env::temp_dir().join(format!(
            "ttsbard-hist-legacy-same-{}-{}",
            std::process::id(),
            n
        ));
        fs::create_dir_all(&base).unwrap();

        assert!(!migrate_legacy_wav_files(&base, &base));

        let _ = fs::remove_dir_all(&base);
    }
}
