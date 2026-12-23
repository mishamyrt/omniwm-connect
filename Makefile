NAME := OmniWM Connect.app
BUNDLE := target/release/$(NAME)
VERSION := $(shell sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
ARCHIVE := target/omniwm-connect_v$(VERSION)_darwin_arm64.tar.gz
PACKAGE := target/package
LOCAL_TAP := local/omniwm-connect
SIGN_IDENTITY ?= -

.PHONY: build check smoke version stage archive install install-local
build:
	cargo build --locked --release
	mkdir -p "$(BUNDLE)/Contents/MacOS" "$(BUNDLE)/Contents/Resources"
	xcrun actool --platform macosx --minimum-deployment-target 26.0 --app-icon AppIcon \
		--output-partial-info-plist target/release/AppIcon.plist --output-format human-readable-text \
		--compile "$(BUNDLE)/Contents/Resources" packaging/AppIcon.icon
	cp packaging/Info.plist "$(BUNDLE)/Contents/"
	plutil -insert CFBundleShortVersionString -string "$(VERSION)" "$(BUNDLE)/Contents/Info.plist"
	/usr/libexec/PlistBuddy -c "Merge target/release/AppIcon.plist" "$(BUNDLE)/Contents/Info.plist"
	rm -f "$(BUNDLE)/Contents/MacOS/omniwm-connect-daemon"
	cp target/release/omniwm-connect-notify "$(BUNDLE)/Contents/MacOS/"
	codesign --force --sign "$(SIGN_IDENTITY)" "$(BUNDLE)"
	codesign --verify --strict "$(BUNDLE)"

check:
	cargo fmt --check
	cargo clippy --locked --all-targets -- -D warnings
	cargo test --locked
	plutil -lint packaging/*.plist

smoke: build
	python3 tests/smoke.py

version:
	@echo "$(VERSION)"

stage: build
	rm -rf "$(PACKAGE)"
	mkdir -p "$(PACKAGE)/omniwm-connect"
	cp -R "$(BUNDLE)" target/release/omniwm-connect-daemon "$(PACKAGE)/"
	cp -R omniwm/omniwm-connect/*.luau omniwm/omniwm-connect/assets target/release/omniwm-connect "$(PACKAGE)/omniwm-connect/"

# Release signing runs between stage and archive so it never modifies Cargo's output.
archive:
	cd "$(PACKAGE)" && for exe in omniwm-connect-daemon omniwm-connect/omniwm-connect "$(NAME)/Contents/MacOS/omniwm-connect-notify"; do \
		test "$$(lipo -archs "$$exe")" = arm64 && codesign --verify --strict "$$exe" || exit 1; \
	done
	codesign --verify --strict "$(PACKAGE)/$(NAME)"
	COPYFILE_DISABLE=1 tar -czf "$(ARCHIVE)" -C "$(PACKAGE)" omniwm-connect-daemon omniwm-connect "$(NAME)"

install: stage
	$(MAKE) archive
	$(MAKE) install-local

install-local:
	@brew tap | grep -qx "$(LOCAL_TAP)" || brew tap-new --no-git "$(LOCAL_TAP)"
	python3 scripts/homebrew_formula.py "$(VERSION)" target --local > "$$(brew --repository $(LOCAL_TAP))/Formula/omniwm-connect.rb"
	@if brew list --versions $(LOCAL_TAP)/omniwm-connect >/dev/null 2>&1; then \
		brew reinstall $(LOCAL_TAP)/omniwm-connect; \
	else \
		brew install $(LOCAL_TAP)/omniwm-connect; \
	fi
