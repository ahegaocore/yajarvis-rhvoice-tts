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
    last_error: Mutex<Option<String>>,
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
                   inner: Mutex::new(None), download_failed_at: Mutex::new(None), last_error: Mutex::new(None) }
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
        } else if let Some(e) = self.last_error.lock().unwrap().clone() {
            format!("Голос «{}» не скачан. Причина: {e}", voice.label)
        } else {
            format!("Голос «{}» ещё не скачан: скачается при первом синтезе или кнопкой «Проверить голос» (нужен интернет).", voice.label)
        }
    }

    /// Скачать данные языка и выбранного голоса (блокирующе).
    pub fn ensure_data_blocking(&self) -> Result<(), String> { self.ensure_data(false) }
    /// Кнопка «Проверить голос»: повтор сразу, без 10-минутного кулдауна.
    pub fn ensure_data_force(&self) -> Result<(), String> { self.ensure_data(true) }
    fn ensure_data(&self, force: bool) -> Result<(), String> {
        let voice = self.voice();
        if self.data_ready(voice) {
            self.prune_other_voices(voice);
            return Ok(());
        }
        {
            let failed = *self.download_failed_at.lock().unwrap();
            if let Some(at) = failed {
                if !force && at.elapsed() < Duration::from_secs(600) {
                    let reason = self.last_error.lock().unwrap().clone()
                        .unwrap_or_else(|| "причина неизвестна".into());
                    let mins = (600 - at.elapsed().as_secs()).div_ceil(60);
                    return Err(format!("{reason} (повтор через ~{mins} мин или кнопкой «Проверить голос»)"));
                }
            }
        }
        // Язык ~5,5 МБ + голос: на Мини 2 места впритык, честно говорим заранее.
        if let Some(free) = free_bytes(&self.data_dir) {
            let need = 5_600_000 + voice_disk_bytes(voice);
            if free < need {
                let e = format!("не хватает места на колонке: свободно {} МБ, нужно ~{} МБ (язык + голос «{}»). Освободите место или выберите голос полегче (Даша ~2,1 МБ, Людмила ~2,6 МБ)",
                    free / 1_000_000, need / 1_000_000, voice.label);
                *self.download_failed_at.lock().unwrap() = Some(Instant::now());
                *self.last_error.lock().unwrap() = Some(e.clone());
                return Err(e);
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
                *self.last_error.lock().unwrap() = None;
                self.prune_other_voices(voice);
                eprintln!("[rhvoice-tts] voice {} data ready", voice.id);
                Ok(())
            }
            Ok(()) => {
                let e = "данные голоса RHVoice не скачались полностью".to_string();
                *self.download_failed_at.lock().unwrap() = Some(Instant::now());
                *self.last_error.lock().unwrap() = Some(e.clone());
                Err(e)
            }
            Err(e) => {
                eprintln!("[rhvoice-tts] download failed: {e}");
                *self.download_failed_at.lock().unwrap() = Some(Instant::now());
                *self.last_error.lock().unwrap() = Some(e.clone());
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
        // Сначала пробуем helper на месте (chmod 0700): копия стоит 2,5 МБ диска.
        if let Some(src) = self.data_dir.parent().map(|p| p.join("rhvoice-tts-helper")).filter(|p| p.exists()) {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if std::fs::set_permissions(&src, std::fs::Permissions::from_mode(0o700)).is_ok() {
                    return Ok(src);
                }
            }
        }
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

/// Размер голоса на колонке (24000), байты — из таблицы README, округлённо вверх.
fn voice_disk_bytes(v: Voice) -> u64 {
    match v.id {
        "irina" => 11_000_000, "arina" => 7_200_000, "anna" => 5_400_000,
        "elena" => 4_300_000, "tatiana" => 9_400_000, "victoria" => 6_900_000,
        "lyudmila" => 2_700_000, "dasha" => 2_200_000, "aleksandr" => 6_200_000,
        "aleksandr-hq" => 6_100_000, "artemiy" => 6_400_000, "evgeniy" => 9_000_000,
        "mikhail" => 7_000_000, "pavel" => 8_400_000, "vitaliy" => 4_900_000,
        "yuriy" => 11_000_000, "seva" => 4_800_000, "vsevolod" => 6_200_000,
        "michal" => 4_100_000, _ => 3_400_000,
    }
}

#[cfg(unix)]
fn free_bytes(dir: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
    let mut st: libc_statvfs = unsafe { std::mem::zeroed() };
    if unsafe { statvfs(c.as_ptr(), &mut st) } != 0 { return None; }
    Some(st.f_bavail as u64 * st.f_frsize as u64)
}
#[cfg(not(unix))]
fn free_bytes(_dir: &Path) -> Option<u64> { None }
#[cfg(unix)]
#[repr(C)]
struct libc_statvfs { f_bsize: u64, f_frsize: u64, f_blocks: u64, f_bfree: u64, f_bavail: u64,
    f_files: u64, f_ffree: u64, f_favail: u64, f_fsid: u64, f_flag: u64, f_namemax: u64,
    f_spare: [i32; 6] }
#[cfg(unix)]
unsafe extern "C" { fn statvfs(path: *const std::ffi::c_char, buf: *mut libc_statvfs) -> i32; }

fn system_root_certs() -> Option<ureq::tls::RootCerts> {
    for path in [std::env::var("SSL_CERT_FILE").unwrap_or_default(),
                 "/etc/ssl/certs/ca-certificates.crt".into(), "/etc/ssl/cert.pem".into()] {
        if path.is_empty() { continue; }
        if let Ok(pem) = std::fs::read(&path) {
            let certs: Vec<ureq::tls::Certificate<'static>> = ureq::tls::parse_pem(&pem)
                .filter_map(|item| match item {
                    Ok(ureq::tls::PemItem::Certificate(cert)) => Some(cert.to_owned()),
                    _ => None,
                }).collect();
            if !certs.is_empty() { return Some(ureq::tls::RootCerts::new_with_certs(&certs)); }
        }
    }
    None
}

fn download_extract(url: &str, dst: &Path, keep: impl Fn(&str) -> bool) -> Result<(), String> {
    let call = |roots: Option<ureq::tls::RootCerts>| {
        let mut config = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(180)));
        if let Some(roots) = roots {
            config = config.tls_config(ureq::tls::TlsConfig::builder().root_certs(roots).build());
        }
        config.build().new_agent().get(url).call()
    };
    let resp = match call(None) {
        Ok(r) => r,
        Err(first) => match system_root_certs() {
            Some(roots) => call(Some(roots))
                .map_err(|e| format!("скачивание с GitHub не удалось: {first}; с системными корнями: {e}"))?,
            None => return Err(format!("скачивание с GitHub не удалось: {first}")),
        },
    };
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
            let mut f = std::fs::File::create(&out)
                .map_err(|e| format!("запись {}: {e}", out.display()))?;
            std::io::copy(&mut entry, &mut f)
                .map_err(|e| format!("запись {}: {e}", out.display()))?;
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
    #[ignore = "live download from GitHub"]
    fn live_download_dasha() {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let dir = std::env::temp_dir().join("rhvoice-live-test");
        let _ = std::fs::remove_dir_all(&dir);
        let v = super::voice_by_setting("dasha");
        super::download_extract(super::RUSSIAN_URL, &dir.join("languages/Russian"), |_| true).unwrap();
        super::download_extract(&super::voice_url(v), &dir.join("voices/Dasha-Rus"),
            |p| p == "voice.info" || p == "voice.params" || p.starts_with("24000/")).unwrap();
        assert!(dir.join("languages/Russian/language.info").exists());
        assert!(dir.join("voices/Dasha-Rus/voice.info").exists());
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
