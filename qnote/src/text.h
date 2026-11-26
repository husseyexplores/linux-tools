// UTF-8 helpers for the editor. All offsets are byte offsets into std::string and every function
// returns an offset that is within [0, size] and on a character boundary (for valid UTF-8, which
// sanitize() guarantees for everything that enters a note).
#pragma once
#include <algorithm>
#include <cctype>
#include <cstddef>
#include <cstdint>
#include <string>

inline bool u8_cont(const std::string &s, size_t i) { return ((unsigned char)s[i] & 0xC0) == 0x80; }

inline size_t u8_next(const std::string &s, size_t i) {
    if (i >= s.size()) return s.size();
    i++;
    while (i < s.size() && u8_cont(s, i)) i++;
    return i;
}

inline size_t u8_prev(const std::string &s, size_t i) {
    if (i == 0) return 0;
    if (i > s.size()) return s.size();
    i--;
    while (i > 0 && u8_cont(s, i)) i--;
    return i;
}

inline size_t u8_fix(const std::string &s, size_t i) {  // clamp to a char boundary
    if (i >= s.size()) return s.size();
    while (i > 0 && u8_cont(s, i)) i--;
    return i;
}

// 0 = space/tab, 1 = word (letters, digits, '_', non-ASCII), 2 = punctuation, 3 = newline
inline int char_class(const std::string &s, size_t i) {
    unsigned char c = (unsigned char)s[i];
    if (c == '\n') return 3;
    if (c == ' ' || c == '\t') return 0;
    if (c >= 0x80 || isalnum(c) || c == '_') return 1;
    return 2;
}

// Ctrl+Left / Ctrl+Backspace: skip spaces, then one run of the same class. Stops at a line start.
inline size_t word_left(const std::string &s, size_t i) {
    i = u8_fix(s, i);
    if (i > 0 && s[i - 1] == '\n') return i - 1;
    while (i > 0 && char_class(s, u8_prev(s, i)) == 0) i = u8_prev(s, i);
    if (i == 0 || s[i - 1] == '\n') return i;
    int c = char_class(s, u8_prev(s, i));
    while (i > 0 && char_class(s, u8_prev(s, i)) == c) i = u8_prev(s, i);
    return i;
}

inline size_t word_right(const std::string &s, size_t i) {
    i = u8_fix(s, i);
    if (i < s.size() && s[i] == '\n') return i + 1;
    while (i < s.size() && char_class(s, i) == 0) i = u8_next(s, i);
    if (i >= s.size() || s[i] == '\n') return i;
    int c = char_class(s, i);
    while (i < s.size() && char_class(s, i) == c) i = u8_next(s, i);
    return i;
}

inline size_t line_start(const std::string &s, size_t i) {
    i = std::min(i, s.size());
    while (i > 0 && s[i - 1] != '\n') i--;
    return i;
}

inline size_t line_end(const std::string &s, size_t i) {
    i = std::min(i, s.size());
    while (i < s.size() && s[i] != '\n') i++;
    return i;
}

// Decode one UTF-8 sequence at s[i]. Returns its length (1-4) and the code point, or 0 if it is
// invalid (bad lead byte, truncated, overlong, surrogate, beyond U+10FFFF).
inline size_t u8_decode(const unsigned char *s, size_t n, size_t i, uint32_t &cp) {
    unsigned char c = s[i];
    size_t len;
    uint32_t min;
    if (c < 0x80) return cp = c, 1;
    if ((c & 0xE0) == 0xC0) len = 2, cp = c & 0x1F, min = 0x80;
    else if ((c & 0xF0) == 0xE0) len = 3, cp = c & 0x0F, min = 0x800;
    else if ((c & 0xF8) == 0xF0) len = 4, cp = c & 0x07, min = 0x10000;
    else return 0;
    if (n - i < len) return 0;
    for (size_t k = 1; k < len; k++) {
        if ((s[i + k] & 0xC0) != 0x80) return 0;
        cp = (cp << 6) | (s[i + k] & 0x3F);
    }
    if (cp < min || cp > 0x10FFFF || (cp >= 0xD800 && cp <= 0xDFFF)) return 0;
    return len;
}

// Make text safe for a note: valid UTF-8 (bad bytes become U+FFFD), CR LF / CR become LF, other
// control characters are dropped (tabs and newlines stay; single_line turns them into spaces).
// Appends at most max_bytes to out, cut at a character boundary.
inline void sanitize_append(const char *data, size_t n, std::string &out, size_t max_bytes, bool single_line) {
    const unsigned char *s = (const unsigned char *)data;
    size_t start = out.size();
    auto room = [&](size_t k) { return out.size() - start + k <= max_bytes; };
    for (size_t i = 0; i < n;) {
        uint32_t cp = 0;
        size_t len = u8_decode(s, n, i, cp);
        if (len == 0) {  // invalid byte
            if (!room(3)) return;
            out += "\xEF\xBF\xBD";
            i++;
            continue;
        }
        if (cp == '\r') {
            if (i + 1 < n && s[i + 1] == '\n') i++;
            cp = '\n';
        }
        if (cp == '\n' || cp == '\t') {
            if (!room(1)) return;
            out += single_line ? ' ' : (char)cp;
        } else if (cp < 0x20 || cp == 0x7F || (cp >= 0x80 && cp < 0xA0)) {
            // other control characters: dropped
        } else {
            if (!room(len)) return;
            out.append((const char *)s + i, len);
        }
        i += len;
    }
}

inline std::string sanitize(const std::string &in, size_t max_bytes, bool single_line = false) {
    std::string out;
    out.reserve(std::min(in.size(), max_bytes));
    sanitize_append(in.data(), in.size(), out, max_bytes, single_line);
    return out;
}

inline std::string trim(const std::string &s) {
    size_t a = s.find_first_not_of(" \t\r\n"), b = s.find_last_not_of(" \t\r\n");
    return a == std::string::npos ? "" : s.substr(a, b - a + 1);
}
