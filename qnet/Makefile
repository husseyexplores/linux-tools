PREFIX   ?= $(HOME)/.local
PKGS     := x11 xext xrandr cairo pangocairo fontconfig
CXX      ?= g++
CC       ?= cc
OPT      ?= -O2 -flto
DEP_CFLAGS ?= $(shell pkg-config --cflags $(PKGS))
DEP_LIBS   ?= $(shell pkg-config --libs $(PKGS))
CXXFLAGS += -std=c++17 $(OPT) -Wall -Wextra -Wno-unused-parameter $(DEP_CFLAGS)
CFLAGS   += -std=c11 $(OPT) -Wall -Wextra -D_GNU_SOURCE
LDFLAGS  += $(OPT) -Wl,--as-needed -Wl,-O1
# The privileged helper gets the usual hardening on top.
HARDEN   := -fstack-protector-strong -D_FORTIFY_SOURCE=3 -fPIE -pie -Wl,-z,relro,-z,now

DAEMON_SRC := src/main.cpp src/monitor.cpp src/net.cpp src/speedtest.cpp src/store.cpp
DAEMON_OBJ := $(DAEMON_SRC:src/%.cpp=build/%.o)

# Sanitizer build for testing: build/san/ (ASan + UBSan, bounds-checked std containers).
SAN_FLAGS := -O1 -g -fno-omit-frame-pointer -fsanitize=address,undefined -fno-sanitize-recover=undefined \
             -D_GLIBCXX_ASSERTIONS
SAN_OBJ := $(DAEMON_SRC:src/%.cpp=build/san/%.o)

all: build/qnet build/qnetd build/qnet-cap

build/qnet: src/client.c src/common.h | build
	$(CC) $(CFLAGS) $(LDFLAGS) -s src/client.c -o $@

build/qnet-cap: src/cap.c src/common.h | build
	$(CC) $(CFLAGS) $(HARDEN) $(LDFLAGS) -s src/cap.c -o $@

build/qnetd: $(DAEMON_OBJ)
	$(CXX) $(LDFLAGS) -s $(DAEMON_OBJ) -o $@ $(DEP_LIBS)

build/%.o: src/%.cpp src/*.h | build
	$(CXX) $(CXXFLAGS) -c $< -o $@

sanitize: build/san/qnetd build/san/qnet build/san/qnet-cap

build/san/qnetd: $(SAN_OBJ)
	$(CXX) $(SAN_FLAGS) $(SAN_OBJ) -o $@ $(DEP_LIBS)

build/san/qnet: src/client.c src/common.h | build/san
	$(CC) -std=c11 -Wall -Wextra -D_GNU_SOURCE $(SAN_FLAGS) src/client.c -o $@

build/san/qnet-cap: src/cap.c src/common.h | build/san
	$(CC) -std=c11 -Wall -Wextra -D_GNU_SOURCE $(SAN_FLAGS) src/cap.c -o $@

build/san/%.o: src/%.cpp src/*.h | build/san
	$(CXX) -std=c++17 -Wall -Wextra -Wno-unused-parameter $(SAN_FLAGS) $(DEP_CFLAGS) -c $< -o $@

build build/san:
	mkdir -p $@

# qnet-cap is replaced only when its source or build flags changed (a stamp next to it holds their
# hash): replacing the file drops the capability install.sh set on it, and setting it again needs
# sudo. A compiler update alone produces a different binary, but no reason to ask again.
CAP_BIN   := $(DESTDIR)$(PREFIX)/bin/qnet-cap
CAP_STAMP := $(DESTDIR)$(PREFIX)/lib/qnet/qnet-cap.src
install: all
	install -Dm755 build/qnet $(DESTDIR)$(PREFIX)/bin/qnet
	install -Dm755 build/qnetd $(DESTDIR)$(PREFIX)/bin/qnetd
	@h=$$({ cat src/cap.c src/common.h; echo '$(CC) $(CFLAGS) $(HARDEN) $(LDFLAGS)'; } | sha256sum | cut -d' ' -f1); \
	if [ -x "$(CAP_BIN)" ] && { [ "$$(cat "$(CAP_STAMP)" 2>/dev/null)" = "$$h" ] || cmp -s build/qnet-cap "$(CAP_BIN)"; }; then \
	  echo "qnet-cap: source unchanged, kept (and its capability)"; \
	else \
	  echo "install -Dm700 build/qnet-cap $(CAP_BIN)"; \
	  install -Dm700 build/qnet-cap "$(CAP_BIN)"; \
	fi; \
	install -Dm644 /dev/null "$(CAP_STAMP)" && echo "$$h" > "$(CAP_STAMP)"

clean:
	rm -rf build

.PHONY: all install clean sanitize
