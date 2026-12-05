APP      := MacConky.app
BUILD    := .build/release/macconky
DIST     := dist
PREFIX   ?= $(HOME)/Applications
BINDIR   ?= $(HOME)/.local/bin
AGENT_ID := io.github.macconky
AGENT    := $(HOME)/Library/LaunchAgents/$(AGENT_ID).plist
CONFIG   ?= $(HOME)/.config/conky/conky.conf

VERSION  := $(shell sed -n 's/.*appVersion = "\(.*\)".*/\1/p' Sources/MacConky/DefaultConfig.swift)
UNIVERSAL := .build/apple/Products/Release/macconky

.PHONY: all build app release install uninstall autostart no-autostart config run snapshot clean

all: app

build:
	swift build -c release

app: build
	rm -rf $(DIST)/$(APP)
	mkdir -p $(DIST)/$(APP)/Contents/MacOS
	cp $(BUILD) $(DIST)/$(APP)/Contents/MacOS/macconky
	cp Resources/Info.plist $(DIST)/$(APP)/Contents/Info.plist
	codesign --force --sign - $(DIST)/$(APP) >/dev/null 2>&1 || true
	@echo "Built $(DIST)/$(APP)"

# Universal (arm64 + x86_64) app bundle zipped for a GitHub release.
release:
	swift build -c release --arch arm64 --arch x86_64
	rm -rf $(DIST)/release && mkdir -p $(DIST)/release/$(APP)/Contents/MacOS
	cp $(UNIVERSAL) $(DIST)/release/$(APP)/Contents/MacOS/macconky
	cp Resources/Info.plist $(DIST)/release/$(APP)/Contents/Info.plist
	codesign --force --sign - $(DIST)/release/$(APP)
	cp themes/glass.conf $(DIST)/release/glass.conf
	cd $(DIST)/release && ditto -c -k --norsrc --noextattr --keepParent $(APP) MacConky-$(VERSION).zip
	cd $(DIST)/release && shasum -a 256 MacConky-$(VERSION).zip > MacConky-$(VERSION).zip.sha256
	@echo "Built $(DIST)/release/MacConky-$(VERSION).zip"

install: app
	mkdir -p $(PREFIX) $(BINDIR)
	rm -rf $(PREFIX)/$(APP)
	cp -R $(DIST)/$(APP) $(PREFIX)/$(APP)
	ln -sf $(PREFIX)/$(APP)/Contents/MacOS/macconky $(BINDIR)/macconky
	@echo "Installed $(PREFIX)/$(APP) and $(BINDIR)/macconky"

config:
	@if [ -f $(CONFIG) ]; then echo "$(CONFIG) already exists"; else \
		mkdir -p $(dir $(CONFIG)) && $(BUILD) -C > $(CONFIG) && echo "Wrote $(CONFIG)"; fi

# Start at login (runs the installed app with the default config lookup).
autostart: install
	mkdir -p $(dir $(AGENT))
	sed "s#__BIN__#$(PREFIX)/$(APP)/Contents/MacOS/macconky#" Resources/launchagent.plist > $(AGENT)
	launchctl bootout gui/$$(id -u) $(AGENT) 2>/dev/null || true
	launchctl bootstrap gui/$$(id -u) $(AGENT)
	@echo "macconky will start at login ($(AGENT))"

no-autostart:
	launchctl bootout gui/$$(id -u) $(AGENT) 2>/dev/null || true
	rm -f $(AGENT)

uninstall: no-autostart
	rm -rf $(PREFIX)/$(APP) $(BINDIR)/macconky

run: build
	$(BUILD)

snapshot: build
	$(BUILD) -s snapshot.png --snapshot-bg 2E3440

clean:
	rm -rf .build $(DIST)
