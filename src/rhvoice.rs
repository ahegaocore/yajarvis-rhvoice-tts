//! Локальная озвучка RHVoice: дословно, бесплатно, без сети после
//! скачивания. Движок — helper-бинарник `rhvoice-tts` в ZIP плагина
//! (статическая сборка RHVoice, GPL-2.0). Данные языка и выбранного
//! голоса в репозиторий и ZIP не кладутся из-за лицензий голосов:
//! скачиваются при первом запуске с официальных репозиториев RHVoice
//! в data-каталог плагина. Скачивается только выбранный голос; после
//! успешной смены прежние голоса удаляются.
//! Протокол helper: stdin — фраза одной строкой UTF-8; stdout — кадры
//! u32 LE длина + PCM16 mono 24000 Гц, кадр длины 0 — конец фразы.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const RUSSIAN_URL: &str = "https://codeload.github.com/RHVoice/Russian/tar.gz/refs/heads/main";

/// Русский голос RHVoice: id для настроек, подпись, имя профиля в
/// voice.info (оно же каталог voices/<profile>) и репозиторий
/// RHVoice/<id>-rus.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Voice {
    pub id: &'static str,
    pub label: &'static str,
    pub profile: &'static str,
}

pub const VOICES: &[Voice] = &[
    Voice { id: "irina", label: "Ирина", profile: "Irina" },
    Voice { id: "arina", label: "Арина", profile: "Arina" },
    Voice { id: "anna", label: "Анна", profile: "Anna" },
    Voice { id: "elena", label: "Елена", profile: "Elena" },
    Voice { id: "tatiana", label: "Татьяна", profile: "Tatiana" },
    Voice { id: "victoria", label: "Виктория", profile: "Victoria" },
    Voice { id: "lyudmila", label: "Людмила", profile: "Lyudmila-Rus" },
    Voice { id: "dasha", label: "Даша", profile: "Dasha-Rus" },
    Voice { id: "aleksandr", label: "Александр", profile: "Aleksandr" },
    Voice { id: "aleksandr-hq", label: "Александр HQ", profile: "Aleksandr-hq" },
    Voice { id: "artemiy", label: "Артемий", profile: "Artemiy" },
    Voice { id: "evgeniy", label: "Евгений", profile: "Evgeniy-Rus" },
    Voice { id: "mikhail", label: "Михаил", profile: "Mikhail" },
    Voice { id: "pavel", label: "Павел", profile: "Pavel" },
    Voice { id: "vitaliy", label: "Виталий", profile: "Vitaliy" },
    Voice { id: "yuriy", label: "Юрий", profile: "Yuriy" },
    Voice { id: "seva", label: "Сева", profile: "Seva" },
    Voice { id: "vsevolod", label: "Всеволод", profile: "Vsevolod" },
    Voice { id: "michal", label: "Михал", profile: "Michal-Rus" },
    Voice { id: "ryhor", label: "Рыгор", profile: "Ryhor-Rus" },
];

pub fn voice_by_setting(setting: &str) -> Voice {
    let s = setting.trim();
    // Самое длинное совпадение подписи: «Александр HQ» не должен
    // матчиться как «Александр».
    VOICES.iter().copied()
        .filter(|v| s.starts_with(v.label) || s.eq_ignore_ascii_case(v.id))
        .max_by_key(|v| v.label.len())
        .unwrap_or(VOICES[0])
}

fn voice_url(voice: Voice) -> String {
    format!("https://codeload.github.com/RHVoice/{}-rus/tar.gz/refs/heads/main", voice.id)
}

pub struct RhVoice {
    data_dir: PathBuf,
    voice: Mutex<Voice>,
    /// Относительная скорость 0.5..=1.5 (настройка в процентах).
    rate: Mutex<f64>,
    inner: Mutex<Option<Helper>>,
    /// Последняя неудача скачивания: не спамим и не ломаем разговор
    /// повторными попытками на каждой фразе.
    download_failed_at: Mutex<Option<Instant>>,
}

struct Helper {
    child: Child,
    stdin: ChildStdin,
    pcm_rx: mpsc::Receiver<Vec<u8>>,
    done_rx: mpsc::Receiver<()>,
}

impl RhVoice {
    pub fn new(data_dir: PathBuf, voice: Voice, rate: f64) -> Self {
        RhVoice { data_dir, voice: Mutex::new(voice), rate: Mutex::new(rate),
                   inner: Mutex::new(None), download_failed_at: Mutex::new(None) }
    }

    pub fn voice(&self) -> Voice { *self.voice.lock().unwrap() }

    /// Смена голоса/скорости из настроек: helper перезапустится,
    /// новый голос скачается при следующем синтезе или прогреве.
    pub fn configure(&self, voice: Voice, rate: f64) {
        let changed = self.voice() != voice || (*self.rate.lock().unwrap() - rate).abs() > f64::EPSILON;
        *self.voice.lock().unwrap() = voice;
        *self.rate.lock().unwrap() = rate;
        if changed {
            if let Some(mut h) = self.inner.lock().unwrap().take() {
                let _ = h.child.kill();
            }
            *self.download_failed_at.lock().unwrap() = None;
        }
    }

    fn voice_data(&self) -> PathBuf { self.data_dir.join("rhvoice-data") }

    fn data_ready(&self, voice: Voice) -> bool {
        self.voice_data().join(format!("voices/{}/voice.info", voice.profile)).exists()
            && self.voice_data().join("languages/Russian/language.info").exists()
    }

    pub fn status(&self) -> String {
        let voice = self.voice();
        if self.data_ready(voice) {
            format!("Голос «{}» на колонке, озвучка локальная.", voice.label)
        } else {
            format!("Голос «{}» ещё не скачан: скачается при первом синтезе или кнопкой «Проверить голос» (нужен интернет).", voice.label)
        }
    }

    /// Скачать данные языка и выбранного голоса (блокирующе).
    pub fn ensure_data_blocking(&self) -> Result<(), String> {
        let voice = self.voice();
        if self.data_ready(voice) {
            self.prune_other_voices(voice);
            return Ok(());
        }
        {
            let failed = *self.download_failed_at.lock().unwrap();
            if let Some(at) = failed {
                if at.elapsed() < Duration::from_secs(600) {
                    return Err("RHVoice недоступен, повтор скачивания позже".into());
                }
            }
        }
        eprintln!("[rhvoice-tts] downloading voice {} data", voice.id);
        let base = self.voice_data();
        let result = download_extract(RUSSIAN_URL, &base.join("languages/Russian"), |_| true)
            .and_then(|_| download_extract(&voice_url(voice),
                &base.join(format!("voices/{}", voice.profile)),
                |p| p == "voice.info" || p == "voice.params" || p.starts_with("24000/")));
        match result {
            Ok(()) if self.data_ready(voice) => {
                *self.download_failed_at.lock().unwrap() = None;
                self.prune_other_voices(voice);
                eprintln!("[rhvoice-tts] voice {} data ready", voice.id);
                Ok(())
            }
            Ok(()) => {
                *self.download_failed_at.lock().unwrap() = Some(Instant::now());
                Err("данные голоса RHVoice не скачались полностью".into())
            }
            Err(e) => {
                *self.download_failed_at.lock().unwrap() = Some(Instant::now());
                Err(e)
            }
        }
    }

    /// Держим только выбранный голос: прежние каталоги голосов удаляем.
    fn prune_other_voices(&self, keep: Voice) {
        let voices_dir = self.voice_data().join("voices");
        if let Ok(entries) = std::fs::read_dir(&voices_dir) {
            for entry in entries.flatten() {
                if entry.file_name().to_string_lossy() != keep.profile {
                    let _ = std::fs::remove_dir_all(entry.path());
                }
            }
        }
    }

    fn helper_path(&self) -> Result<PathBuf, String> {
        // Остальные файлы ZIP лежат в родительской директории data (0644):
        // копируем helper в data и ставим 0700.
        let dst = self.data_dir.join("rhvoice-tts-helper");
        if !dst.exists() {
            let src = self.data_dir.parent()
                .map(|p| p.join("rhvoice-tts-helper"))
                .filter(|p| p.exists())
                .ok_or("helper rhvoice-tts-helper не найден в пакете плагина")?;
            std::fs::copy(&src, &dst).map_err(|e| format!("копирование rhvoice-tts-helper: {e}"))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&dst, std::fs::Permissions::from_mode(0o700));
            }
        }
        Ok(dst)
    }

    fn start_helper(&self) -> Result<Helper, String> {
        self.ensure_data_blocking()?;
        let voice = self.voice();
        let rate = *self.rate.lock().unwrap();
        let bin = self.helper_path()?;
        let mut child = Command::new(&bin)
            .arg(self.voice_data())
            .arg(voice.profile)
            .arg(format!("{rate:.3}"))
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("запуск rhvoice-tts-helper: {e}"))?;
        let stdin = child.stdin.take().ok_or("rhvoice-tts-helper stdin")?;
        let mut stdout = child.stdout.take().ok_or("rhvoice-tts-helper stdout")?;
        let stderr = child.stderr.take().ok_or("rhvoice-tts-helper stderr")?;
        let (pcm_tx, pcm_rx) = mpsc::channel::<Vec<u8>>();
        let (done_tx, done_rx) = mpsc::channel::<()>();
        std::thread::spawn(move || {
            loop {
                let mut len_buf = [0u8; 4];
                if stdout.read_exact(&mut len_buf).is_err() { break; }
                let n = u32::from_le_bytes(len_buf) as usize;
                if n == 0 {
                    if done_tx.send(()).is_err() { break; }
                    continue;
                }
                if n > 16 * 1024 * 1024 { break; }
                let mut buf = vec![0u8; n];
                if stdout.read_exact(&mut buf).is_err() { break; }
                if pcm_tx.send(buf).is_err() { break; }
            }
        });
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines() {
                match line {
                    Ok(l) => eprintln!("[rhvoice] {l}"),
                    Err(_) => break,
                }
            }
        });
        Ok(Helper { child, stdin, pcm_rx, done_rx })
    }

    /// Синтез фразы целиком (блокирующе, быстро: RTF ~0.19 на Мини 2).
    /// Возвращает PCM16 mono 24000 Гц.
    pub fn synth_blocking(&self, text: &str) -> Result<Vec<u8>, String> {
        let text: String = text.chars().filter(|c| *c != '\n' && *c != '\r').collect();
        if text.trim().is_empty() {
            return Ok(Vec::new());
        }
        let mut guard = self.inner.lock().unwrap();
        if guard.is_none() {
            *guard = Some(self.start_helper()?);
        }
        let helper = guard.as_mut().unwrap();
        while helper.pcm_rx.try_recv().is_ok() {}
        while helper.done_rx.try_recv().is_ok() {}
        if let Err(e) = writeln!(helper.stdin, "{text}").and_then(|_| helper.stdin.flush()) {
            *guard = None;
            return Err(format!("rhvoice-tts-helper запись: {e}"));
        }
        let mut pcm = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            while let Ok(chunk) = helper.pcm_rx.try_recv() {
                pcm.extend_from_slice(&chunk);
            }
            if helper.done_rx.try_recv().is_ok() {
                while let Ok(chunk) = helper.pcm_rx.try_recv() {
                    pcm.extend_from_slice(&chunk);
                }
                break;
            }
            if Instant::now() > deadline {
                if let Some(mut h) = guard.take() {
                    let _ = h.child.kill();
                }
                return Err("rhvoice-tts-helper таймаут синтеза".into());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        Ok(pcm)
    }
}

fn download_extract(url: &str, dst: &Path, keep: impl Fn(&str) -> bool) -> Result<(), String> {
    let resp = ureq::get(url).call().map_err(|e| format!("скачивание {url}: {e}"))?;
    let reader = resp.into_body().into_reader();
    let gz = flate2::read::GzDecoder::new(reader);
    let mut archive = tar::Archive::new(gz);
    std::fs::create_dir_all(dst).map_err(|e| e.to_string())?;
    for entry in archive.entries().map_err(|e| e.to_string())? {
        let mut entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path().map_err(|e| e.to_string())?.into_owned();
        let rel: PathBuf = path.components().skip(1).collect();
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        if rel_str.is_empty() || !keep(&rel_str) || rel_str.contains("..") {
            continue;
        }
        let out = dst.join(&rel);
        if entry.header().entry_type().is_dir() {
            let _ = std::fs::create_dir_all(&out);
        } else {
            if let Some(parent) = out.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let mut buf = Vec::new();
            entry.read_to_end(&mut buf).map_err(|e| e.to_string())?;
            std::fs::write(&out, buf).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

/// Base64 для tts.speak audio (без лишней зависимости).
pub fn b64(data: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity((data.len() + 2) / 3 * 4);
    for chunk in data.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        out.push(TABLE[(b[0] >> 2) as usize] as char);
        out.push(TABLE[(((b[0] & 3) << 4) | (b[1] >> 4)) as usize] as char);
        out.push(if chunk.len() > 1 { TABLE[(((b[1] & 15) << 2) | (b[2] >> 6)) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { TABLE[(b[2] & 63) as usize] as char } else { '=' });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{b64, voice_by_setting, voice_url, VOICES};

    #[test]
    fn voices_table_and_setting_parse() {
        assert_eq!(VOICES.len(), 20);
        assert_eq!(VOICES[0].id, "irina");
        assert_eq!(voice_by_setting("Арина (женский, ~7,1 МБ)").id, "arina");
        assert_eq!(voice_by_setting("Александр HQ (мужской, ~6,0 МБ)").id, "aleksandr-hq");
        assert_eq!(voice_by_setting("").id, "irina");
        assert_eq!(voice_by_setting("нет такого").id, "irina");
        // Репозитории RHVoice живут на main, master даёт 404 на codeload.
        assert!(voice_url(VOICES[0]).ends_with("/irina-rus/tar.gz/refs/heads/main"));
        assert!(super::RUSSIAN_URL.ends_with("/Russian/tar.gz/refs/heads/main"));
    }

    #[test]
    fn b64_vectors() {
        assert_eq!(b64(b""), "");
        assert_eq!(b64(b"f"), "Zg==");
        assert_eq!(b64(b"fo"), "Zm8=");
        assert_eq!(b64(b"foo"), "Zm9v");
        assert_eq!(b64(&[0xff, 0x00, 0x7f]), "/wB/");
    }
}
