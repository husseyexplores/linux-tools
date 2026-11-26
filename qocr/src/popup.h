#pragma once
#include "ocr.h"
#include "x11.h"

enum PopupResult { POP_CLOSED, POP_RETAKE, POP_FAILED };

// The preview: an editable box with the OCR'd text, mode chips (Text / Lines / Code / QR) and a hint line.
// Enter copies the (edited) text and closes. cancel_fd readable (the hotkey pressed again) closes it.
PopupResult show_preview(const Config &cfg, Session &s, const std::string &initial, const Rect &near, int cancel_fd);
