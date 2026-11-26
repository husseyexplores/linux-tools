PREFIX   ?= $(HOME)/.local
PKGS     := x11 xext xrandr cairo pangocairo
CXX      ?= g++
OPT      ?= -O2 -flto
DEP_CFLAGS ?= $(shell pkg-config --cflags $(PKGS))
DEP_LIBS   ?= $(shell pkg-config --libs $(PKGS))
CXXFLAGS += -std=c++17 $(OPT) -Wall -Wextra -Wno-unused-parameter $(DEP_CFLAGS)
LDFLAGS  += $(OPT) -Wl,--as-needed -Wl,-O1

SRC := $(wildcard src/*.cpp)
OBJ := $(SRC:src/%.cpp=build/%.o)

all: build/qocr

build/qocr: $(OBJ)
	$(CXX) $(LDFLAGS) -s $(OBJ) -o $@ $(DEP_LIBS) -ldl

build/%.o: src/%.cpp src/*.h | build
	$(CXX) $(CXXFLAGS) -c $< -o $@

build:
	mkdir -p build

install: all
	install -Dm755 build/qocr $(DESTDIR)$(PREFIX)/bin/qocr

clean:
	rm -rf build

.PHONY: all install clean
