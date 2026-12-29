# Copyright © 2026 Wayne Davies. Free software under the GNU General Public License, version 3 or later.
# See LICENSE for the full text.
# SPDX-License-Identifier: GPL-3.0-or-later

# Keepr — build, sign and install the app.

APP      := src-tauri/target/release/bundle/macos/Keepr.app

# The signing certificate is named in signing.local, which is untracked: the name of a keychain
# identity is local to the machine that holds it. Copy signing.local.example and put your own
# certificate's name in it. Without one the build is signed ad hoc, and macOS forgets Keepr's
# permissions (Full Disk Access, Keychain items) after every rebuild. make app and install-app sign
# but don't notarise; make release has Apple notarise the app and the DMG (tools/notarize.py).
-include signing.local
SIGN_ID  := $(APPLE_SIGNING_IDENTITY)
# "-" is an ad-hoc signature: an empty identity makes the bundler fail instead.
export APPLE_SIGNING_IDENTITY := $(if $(SIGN_ID),$(SIGN_ID),-)

.PHONY: check test lint fmt app install-app install-cli dmg release dev icons sign-check screenshots

## cargo test (the engine and the app), TypeScript type-check and tests (vitest), the tools' Python tests, then make lint.
check:
	cd src-tauri && cargo test -p keepr-engine && cargo test --lib -p keepr
	npx tsc --noEmit -p tsconfig.json
	npx vitest run
	python3 -m unittest discover -s tools -p "*_test.py"
	@$(MAKE) --no-print-directory lint

## Formatting (rustfmt, Prettier), Clippy, ESLint, ruff, SwiftLint and the licence headers, all checked, nothing changed.
lint:
	node tools/tauri-versions.mjs
	cd src-tauri && cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings
	npx prettier --check .
	npx eslint .
	ruff check tools && ruff format --check tools
	swiftlint lint --strict --quiet
	python3 tools/license_headers.py --check

## Reformat everything, and add the licence header to any source file without one.
fmt:
	cd src-tauri && cargo fmt --all
	npx prettier --write .
	ruff check --fix tools && ruff format tools
	python3 tools/license_headers.py

test: check

# Release builds strip the builder's home directory out of the binary (Rust bakes absolute
# paths into panic metadata). Debug builds skip this so `make dev` keeps its incremental cache.
RELEASE_RUSTFLAGS := --remap-path-prefix=$(HOME)=/build --remap-path-scope=object
# macOS 27's linker (ld-27037) sometimes writes a library whose string table dyld refuses
# ("mis-aligned LINKEDIT string pool"), so rustc can't load a proc macro it has just built and
# stops with "can't find crate" (E0463). Release builds link with Rust's own lld instead; lld
# can't read the macOS 27 SDK's .tbd files, so it links against the 26.x SDK when that's there.
LLD_DIR := $(shell rustc --print sysroot)/lib/rustlib/aarch64-apple-darwin/bin/gcc-ld
OLD_SDK := $(wildcard /Library/Developer/CommandLineTools/SDKs/MacOSX26*.sdk)
ifneq ($(OLD_SDK),)
RELEASE_RUSTFLAGS += -Clink-arg=-fuse-ld=lld -Clink-arg=-B$(LLD_DIR)
RELEASE_ENV := SDKROOT=$(lastword $(OLD_SDK))
endif

# Each release build bumps the version (tools/bump_version.py: 0.1.0 → 0.1.1) and gets its own
# build number, the same on the app (CFBundleVersion) and the binary (Settings shows both).
BUILD := $(shell date +%Y%m%d.%H%M%S)

## Bump the version (or set it: make app VERSION=1.1.0) and build the .app, signed with the identity in signing.local when there is one.
app:
	@echo "version $$(python3 tools/bump_version.py $(VERSION)), build $(BUILD)"
	KEEPR_BUILD=$(BUILD) $(RELEASE_ENV) RUSTFLAGS="$(RELEASE_RUSTFLAGS)" npm run tauri build -- --config '{"bundle":{"macOS":{"bundleVersion":"$(BUILD)"}}}'
	@# -Fx: the identity is fixed text, since a Developer ID name's "(TEAMID)" would be a group to grep -E.
	@if [ -n "$(SIGN_ID)" ]; then \
	  codesign -dv --verbose=2 "$(APP)" 2>&1 | grep -Fx "Authority=$(SIGN_ID)" >/dev/null \
	    && echo "signed with $(SIGN_ID)" \
	    || { echo "WARNING: app is not signed with $(SIGN_ID)"; exit 1; }; \
	else echo "note: no signing.local, so the app is signed ad hoc"; fi

## Build and replace /Applications/Keepr.app.
install-app: app
	@pkill -x Keepr 2>/dev/null || true
	@rm -rf "/Applications/Keepr.app"
	@ditto "$(APP)" "/Applications/Keepr.app"
	@echo "installed /Applications/Keepr.app"
	@/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -f "/Applications/Keepr.app"

## Link the installed app's binary in as `keepr`, for the command line (docs/development.md).
BIN_DIR ?= $(HOME)/.local/bin
install-cli:
	@mkdir -p "$(BIN_DIR)"
	@ln -sf "/Applications/Keepr.app/Contents/MacOS/Keepr" "$(BIN_DIR)/keepr"
	@echo "linked $(BIN_DIR)/keepr; try: keepr --help"

## Pack the built app into the release DMG (src-tauri/target/release/bundle/dmg/), laid out like other Mac installers, beside the signed update files (Keepr.app.tar.gz, latest.json; NOTES="…" is what's new in them).
dmg:
	@python3 tools/dmg/make_dmg.py
	@python3 tools/update_files.py --notes "$$NOTES"

## Release: make release NOTES="What's new" bumps the version, builds the app and the DMG and has Apple notarise them, commits the bump, pushes, creates the GitHub release and installs the app (not with INSTALL=0). DRY_RUN=1 prints the steps (tools/release.py).
release:
	@python3 tools/release.py

## Redraw design/icon.png and the tray template, then regenerate the Tauri icon set.
icons:
	@python3 tools/make_icons.py
	@npx tauri icon design/icon.png >/dev/null
	@rm -rf src-tauri/icons/android src-tauri/icons/ios
	@echo "regenerated src-tauri/icons"

## Retake docs/images/*-light.png and *-dark.png from tools/screenshots/scenes.json.
screenshots:
	@python3 tools/screenshots.py

sign-check:
	@codesign -dv --verbose=2 "/Applications/Keepr.app" 2>&1 | grep -E "^(Identifier|Authority|Signature|TeamIdentifier)"

## Run the app with the frontend hot-reloading. Rust changes wait for the next `make dev`: a
## rebuild would relaunch the app, and every launch asks for the Keychain password.
dev:
	npm run tauri dev -- --no-watch
