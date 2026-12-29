#pragma once
// Минимальный шим вместо Boost: ядру RHVoice (voice.cpp) нужны только эти две
// функции. Тянуть весь Boost ради них в статическую musl-сборку не нужно.
#include <algorithm>
#include <locale>
#include <string>

namespace boost {
inline std::string to_lower_copy(const std::string& s, const std::locale& loc) {
  std::string r = s;
  std::transform(r.begin(), r.end(), r.begin(),
                 [&](char c) { return std::tolower(c, loc); });
  return r;
}
inline std::string replace_all_copy(std::string s, const std::string& from,
                                    const std::string& to) {
  size_t p = 0;
  while ((p = s.find(from, p)) != std::string::npos) {
    s.replace(p, from.size(), to);
    p += to.size();
  }
  return s;
}
} // namespace boost
