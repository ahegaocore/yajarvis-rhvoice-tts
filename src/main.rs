//! Плагин «RHVoice TTS» для YaJarvis 1.0.0: локальная озвучка RHVoice
//! для «Своего пайплайна STT→LLM→TTS», шаг TTS. 20 русских голосов на
//! выбор в настройках (по умолчанию Ирина), скачивается только
//! выбранный голос и русский язык при первом запуске; при смене голоса
//! прежний удаляется. Синтез на колонке, без сети и ключа.
//!
//! tts.speak: PCM16 mono 24000 Гц base64. Недоступность голоса не ломает
//! разговор: короткая тишина без ошибки в ядро, повтор скачивания не
//! чаще раза в 10 минут; причина видна кнопкой «Проверить голос».

use jarvis_plugin_sdk::{Map, Plugin, Response, Value, json, process};
use std::sync::Arc;

mod rhvoice;
use rhvoice::{RhVoice, Voice};

const HOWTO: &str = "RHVoice TTS — локальная озвучка для «Своего пайплайна (STT → LLM → TTS)». Выберите голос в настройках плагина (по умолчанию Ирина; скачивается только выбранный голос и русский язык, нужен интернет при первом запуске). Затем профиль ассистента → «Свой пайплайн» → шаг TTS — RHVoice TTS. Кнопка «Проверить голос» скачает голос и проверит синтез.";

struct Settings {
    voice: Voice,
    rate: f64,
}

impl Settings {
    fn from_map(m: &Map<String, Value>) -> Self {
        let voice = rhvoice::voice_by_setting(
            m.get("voice").and_then(Value::as_str).unwrap_or(""));
        let speed = m.get("speed").and_then(Value::as_f64).unwrap_or(0.0).clamp(-50.0, 50.0);
        Settings { voice, rate: 1.0 + speed / 100.0 }
    }
}

struct RhVoicePlugin {
    engine: Arc<RhVoice>,
}

impl RhVoicePlugin {
    fn warm(&self) {
        let engine = self.engine.clone();
        std::thread::spawn(move || {
            if let Err(e) = engine.ensure_data_blocking() {
                eprintln!("[rhvoice-tts] voice data unavailable: {e}");
            } else {
                let _ = engine.synth_blocking("Привет.");
                eprintln!("[rhvoice-tts] warm voice={}", engine.voice().id);
            }
        });
    }
}

impl Plugin for RhVoicePlugin {
    fn configure(&self, settings: Map<String, Value>) {
        let s = Settings::from_map(&settings);
        self.engine.configure(s.voice, s.rate);
        eprintln!("[rhvoice-tts] configure voice={}", s.voice.id);
        self.warm();
    }

    fn request(&self, method: &str, params: Value) -> Response<'_> {
        let engine = self.engine.clone();
        let method = method.to_owned();
        Box::pin(async move {
            match method.as_str() {
                "tts.speak" => {
                    let text = params["text"].as_str().unwrap_or("").trim().to_string();
                    if text.is_empty() {
                        return Ok(json!({"audio": rhvoice::b64(&vec![0u8; 4800]), "rate": 24000}));
                    }
                    let pcm = tokio::task::spawn_blocking(move || engine.synth_blocking(&text)).await;
                    match pcm {
                        Ok(Ok(pcm)) if !pcm.is_empty() => {
                            eprintln!("[rhvoice-tts] tts.speak pcm={}", pcm.len());
                            Ok(json!({"audio": rhvoice::b64(&pcm), "rate": 24000}))
                        }
                        Ok(Ok(_)) => Ok(json!({"audio": rhvoice::b64(&vec![0u8; 4800]), "rate": 24000})),
                        Ok(Err(e)) => {
                            eprintln!("[rhvoice-tts] unavailable, silence: {e}");
                            Ok(json!({"audio": rhvoice::b64(&vec![0u8; 4800]), "rate": 24000}))
                        }
                        Err(e) => {
                            eprintln!("[rhvoice-tts] task failed, silence: {e}");
                            Ok(json!({"audio": rhvoice::b64(&vec![0u8; 4800]), "rate": 24000}))
                        }
                    }
                }
                "tts.voices" => {
                    let v = engine.voice();
                    Ok(json!([{"id": v.id, "name": v.label,
                               "note": "RHVoice, локально на колонке"}]))
                }
                "panel.action" => {
                    let action = params["action"].as_str().unwrap_or("").to_string();
                    let result = tokio::task::spawn_blocking(move || match action.as_str() {
                        "test" => match engine.ensure_data_blocking()
                            .and_then(|_| engine.synth_blocking("Привет, это проверка голоса."))
                        {
                            Ok(pcm) if !pcm.is_empty() =>
                                format!("Голос «{}» работает: синтез на колонке, {} байт PCM.", engine.voice().label, pcm.len()),
                            Ok(_) => "Синтез вернул пустой звук.".into(),
                            Err(e) => format!("Голос недоступен: {e}"),
                        },
                        "status" => engine.status(),
                        "how-to" => HOWTO.into(),
                        _ => "Неизвестное действие.".into(),
                    }).await;
                    match result {
                        Ok(message) => Ok(json!({"message": message.chars().take(500).collect::<String>()})),
                        Err(e) => {
                            eprintln!("[rhvoice-tts] panel.action task failed: {e}");
                            Ok(json!({"message": "Внутренняя ошибка плагина, попробуйте ещё раз."}))
                        }
                    }
                }
                "command" => Ok(Value::Null),
                "voice.command" => Ok(json!({"status": "declined"})),
                other => {
                    eprintln!("[rhvoice-tts] unknown method {other}");
                    Ok(Value::Null)
                }
            }
        })
    }
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() -> std::io::Result<()> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    eprintln!("[rhvoice-tts] starting (local RHVoice TTS provider)");
    process::serve(|init| {
        let data_dir = std::env::current_dir()
            .unwrap_or_else(|_| std::path::PathBuf::from("."));
        let s = Settings::from_map(&init.settings);
        let plugin = RhVoicePlugin {
            engine: Arc::new(RhVoice::new(data_dir, s.voice, s.rate)),
        };
        plugin.warm();
        Ok(Box::new(plugin))
    }).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_parse_voice_and_speed() {
        let mut m = Map::new();
        m.insert("voice".into(), json!("Юрий (мужской, ~10,9 МБ)"));
        m.insert("speed".into(), json!(20));
        let s = Settings::from_map(&m);
        assert_eq!(s.voice.id, "yuriy");
        assert!((s.rate - 1.2).abs() < 1e-9);
        let s = Settings::from_map(&Map::new());
        assert_eq!(s.voice.id, "irina");
        assert!((s.rate - 1.0).abs() < 1e-9);
    }

    #[test]
    fn howto_fits_panel() {
        assert!(HOWTO.chars().count() <= 500);
        assert!(HOWTO.contains("шаг TTS"));
    }
}
