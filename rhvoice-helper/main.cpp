// rhvoice-tts: постоянный RHVoice-синтезатор для плагина RHVoice TTS.
//
// Протокол:
//   argv: rhvoice-tts-helper <data_dir> [voice] [rate]
//         voice по умолчанию "Irina", rate — относительная скорость.
//         data_dir — каталог с languages/ и voices/ (как в RHVoice data).
//   stdin:  одна фраза = одна строка UTF-8, завершённая '\n'.
//           Пустая строка — пустой ответ (сразу кадр конца фразы).
//           EOF — штатное завершение, код 0.
//   stdout: бинарный поток кадров, каждый кадр:
//             u32 little-endian длина N, затем N байт PCM16 mono 24000 Гц.
//           Кадры с N>0 — аудио по мере синтеза (стриминг, не вся фраза целиком).
//           Кадр N=0 — конец фразы. Ровно один такой кадр на каждую строку stdin.
//   stderr: текстовые строки для лога родителя:
//             "READY" — один раз после прогрева, можно слать фразы;
//             "ERR ..." — ошибка фразы (кадр конца всё равно придёт в stdout).
//           Аудио в stderr никогда не пишется.
//
// Прогрев: при старте синтезируется короткая фраза в никуда, чтобы первая
// настоящая фраза не платила за ленивую загрузку голоса/языка.

#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <string>
#include <iostream>

#include "RHVoice.h"

namespace {

bool g_discard = true; // во время прогрева аудио не пишем

bool write_all(const void* buf, size_t n) {
  const char* p = static_cast<const char*>(buf);
  while (n > 0) {
    size_t w = std::fwrite(p, 1, n, stdout);
    if (w == 0) return false;
    p += w;
    n -= w;
  }
  return true;
}

bool write_frame(const void* buf, uint32_t n) {
  uint8_t hdr[4] = {uint8_t(n), uint8_t(n >> 8), uint8_t(n >> 16), uint8_t(n >> 24)};
  return write_all(hdr, 4) && (n == 0 || write_all(buf, n));
}

int on_set_sample_rate(int rate, void*) {
  if (rate != 24000) std::fprintf(stderr, "ERR sample_rate=%d (ожидалось 24000)\n", rate);
  return 1;
}

int on_play_speech(const short* samples, unsigned int count, void*) {
  if (g_discard) return 1;
  // Один кадр на колбэк RHVoice: родитель может играть аудио до конца фразы.
  return write_frame(samples, count * 2) && std::fflush(stdout) == 0 ? 1 : 0;
}

double g_rate = 1;

bool speak(RHVoice_tts_engine engine, const char* voice, const std::string& text) {
  RHVoice_synth_params sp;
  std::memset(&sp, 0, sizeof sp);
  sp.voice_profile = voice;
  sp.relative_rate = g_rate;
  sp.relative_pitch = 1;
  sp.relative_volume = 1;
  RHVoice_message msg =
      RHVoice_new_message(engine, text.data(), text.size(), RHVoice_message_text, &sp, nullptr);
  if (!msg) return false;
  int ok = RHVoice_speak(msg);
  RHVoice_delete_message(msg);
  return ok != 0;
}

} // namespace

int main(int argc, char** argv) {
  if (argc < 2) {
    std::fprintf(stderr, "usage: %s <data_dir> [voice]\n", argv[0]);
    return 2;
  }
  const char* data_dir = argv[1];
  const char* voice = argc > 2 ? argv[2] : "Irina";
  if (argc > 3) {
    g_rate = std::atof(argv[3]);
    if (g_rate < 0.5) g_rate = 0.5;
    if (g_rate > 1.5) g_rate = 1.5;
  }
  const char* paths[] = {data_dir, nullptr};

  RHVoice_init_params p;
  std::memset(&p, 0, sizeof p);
  p.data_path = data_dir;
  p.config_path = data_dir;
  p.resource_paths = paths;
  p.callbacks.set_sample_rate = on_set_sample_rate;
  p.callbacks.play_speech = on_play_speech;
  p.options = RHVoice_preload_voices;

  RHVoice_tts_engine engine = RHVoice_new_tts_engine(&p);
  if (!engine) {
    std::fprintf(stderr, "ERR engine init failed (data_dir=%s)\n", data_dir);
    return 1;
  }

  g_discard = true;
  if (!speak(engine, voice, "Привет.")) {
    std::fprintf(stderr, "ERR warmup failed (voice=%s)\n", voice);
    RHVoice_delete_tts_engine(engine);
    return 1;
  }
  g_discard = false;
  std::fprintf(stderr, "READY\n");
  std::fflush(stderr);

  std::string line;
  while (std::getline(std::cin, line)) {
    if (!line.empty() && line.back() == '\r') line.pop_back();
    if (!line.empty() && !speak(engine, voice, line))
      std::fprintf(stderr, "ERR synth failed\n");
    if (!write_frame(nullptr, 0) || std::fflush(stdout) != 0) break; // родитель ушёл
  }

  RHVoice_delete_tts_engine(engine);
  return 0;
}
