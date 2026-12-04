// Config, the Omarchy theme and the small state file.
#pragma once
#include <cstddef>
#include <cstdint>
#include <string>
#include <utility>
#include <vector>

struct Config {
    std::string font = "Sans 10";
    int width = 520;          // logical px at 96 dpi
    int rows = 8;             // process rows in the list
    int interval = 1000;      // ms between samples while the window is open
    int history = 60;         // samples in the throughput graph
    bool bits = false;        // rates in bit/s (Mb/s) instead of byte/s (MB/s)
    std::string ping_host = "1.1.1.1";  // "internet" health check (IPv4 address or host name)
    std::string dns_name = "example.com";  // name looked up for the DNS check
    std::string dns_server;   // empty = the system's resolver (systemd-resolved's upstream when it runs)
    bool pinned = true;       // first run only; then the pin button's last state is kept
    bool close_button = true;
    bool pin_button = true;
    bool context_menu = true;
    bool confirm_kill = true;  // ask before ending a process
    // Speed test (runs only when started)
    bool speed_test = true;    // show the speed test box
    int speed_test_seconds = 8;  // per direction
    int speed_test_streams = 4;  // parallel transfers
    std::string speed_test_server = "auto";  // auto (nearest), or (part of) a server's name
    // Your own server (added to the list as "Custom"): a big download, a POST target, and
    // optionally a small URL for the auto probe (default: the upload URL).
    std::string speed_test_down_url, speed_test_up_url, speed_test_ping_url;
    bool omarchy_theme = false;
    // Layout, in px at 96 dpi (scaled with Xft.dpi)
    double radius = 0;
    double window_radius = 0;
    double window_padding = 6;
    double row_gap = 6;
    double box_padding_x = 12;
    double box_padding_y = 9;
    double border_width = 1;
    double window_border = 1;
    std::vector<std::pair<std::string, std::string>> keys;
    uint32_t bg = 0x1b1d23, field = 0x262931, border = 0x3a3f4b, fg = 0xe8e8ea, dim = 0x8b919c,
             accent = 0x6f9fd8, download = 0x6f9fd8, upload = 0xc58fd8, sel = 0x2f4f7f, good = 0x7fc08a, warn = 0xe0b45e,
             error = 0xe0707a;
    uint32_t border_focused = 0x4a5872;  // window border while the window has keyboard focus
};

std::string config_path();
std::string omarchy_current_dir();  // holds the current Omarchy theme ("theme/colors.toml")
Config load_config();
// What qnet remembers between runs: ~/.local/state/qnet/state.
struct State {
    int pinned = -1;           // -1 = never saved
    std::string speed_server;  // picked in the server menu; empty = never picked
};
State load_state();
void save_state(const State &s);
// Read at most `limit` bytes of a file. False if it can't be opened.
bool read_file(const std::string &path, std::string &out, size_t limit);
