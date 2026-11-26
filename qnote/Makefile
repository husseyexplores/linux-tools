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

DAEMON_SRC := src/main.cpp src/store.cpp
DAEMON_OBJ := $(DAEMON_SRC:src/%.cpp=build/%.o)

# Sanitizer build for testing: build/san/qnoted (ASan + UBSan, bounds-checked std containers).
SAN_FLAGS := -O1 -g -fno-omit-frame-pointer -fsanitize=address,undefined -fno-sanitize-recover=undefined \
             -D_GLIBCXX_ASSERTIONS
SAN_OBJ := $(DAEMON_SRC:src/%.cpp=build/san/%.o)

all: build/qnote build/qnoted

build/qnote: src/client.c src/common.h | build
	$(CC) $(CFLAGS) $(LDFLAGS) -s src/client.c -o $@

build/qnoted: $(DAEMON_OBJ)
	$(CXX) $(LDFLAGS) -s $(DAEMON_OBJ) -o $@ $(DEP_LIBS)

build/%.o: src/%.cpp src/*.h | build
	$(CXX) $(CXXFLAGS) -c $< -o $@

sanitize: build/san/qnoted build/san/qnote

build/san/qnoted: $(SAN_OBJ)
	$(CXX) $(SAN_FLAGS) $(SAN_OBJ) -o $@ $(DEP_LIBS)

build/san/qnote: src/client.c src/common.h | build/san
	$(CC) -std=c11 -Wall -Wextra -D_GNU_SOURCE $(SAN_FLAGS) src/client.c -o $@

build/san/%.o: src/%.cpp src/*.h | build/san
	$(CXX) -std=c++17 -Wall -Wextra -Wno-unused-parameter $(SAN_FLAGS) $(DEP_CFLAGS) -c $< -o $@

build build/san:
	mkdir -p $@

install: all
	install -Dm755 build/qnote $(DESTDIR)$(PREFIX)/bin/qnote
	install -Dm755 build/qnoted $(DESTDIR)$(PREFIX)/bin/qnoted

clean:
	rm -rf build

.PHONY: all install clean sanitize
