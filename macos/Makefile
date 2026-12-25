# TailClip for Mac. `make` builds and signs dist/TailClip.app; `make dmg` also makes a
# notarized disk image (needs NOTARY_PROFILE, see scripts/notarize.sh).
APP := TailClip
BUNDLE := dist/$(APP).app
# The app shares TailClip's version (repo root VERSION); build number = 0.4.0 -> 400.
VERSION := $(shell cat ../VERSION)
BUILD_NUMBER := $(shell echo $(VERSION) | awk -F. '{print $$1*10000+$$2*100+$$3}')
DMG := dist/$(APP)-$(VERSION).dmg
# One app for Apple silicon and Intel. macOS treats an app by the SDK it says it was built
# with; SwiftPM would write the oldest macOS we support there, so this names the one
# TailClip was made and tested for.
RELEASE := swift build -c release --arch arm64 --arch x86_64 \
	-Xlinker -platform_version -Xlinker macos -Xlinker 14.0 -Xlinker 15.4

.PHONY: all build bundle dmg test run clean

all: bundle

build:
	$(RELEASE)

bundle: build
	rm -rf $(BUNDLE)
	mkdir -p $(BUNDLE)/Contents/MacOS $(BUNDLE)/Contents/Resources
	cp "$$($(RELEASE) --show-bin-path)/$(APP)" $(BUNDLE)/Contents/MacOS/
	strip -x $(BUNDLE)/Contents/MacOS/$(APP)
	cp Resources/Info.plist $(BUNDLE)/Contents/
	/usr/libexec/PlistBuddy -c "Set :CFBundleShortVersionString $(VERSION)" -c "Set :CFBundleVersion $(BUILD_NUMBER)" $(BUNDLE)/Contents/Info.plist
	cp Resources/AppIcon.icns Resources/MenuIconTemplate.png Resources/MenuIconTemplate@2x.png $(BUNDLE)/Contents/Resources/
	scripts/sign_app.sh $(BUNDLE)
	@du -sh $(BUNDLE)

dmg: bundle
	scripts/notarize.sh $(BUNDLE)
	rm -rf $(DMG) dist/dmg && mkdir -p dist/dmg
	ditto $(BUNDLE) dist/dmg/$(APP).app
	ln -s /Applications dist/dmg/Applications
	hdiutil create -quiet -volname "$(APP)" -srcfolder dist/dmg -ov -format ULFO $(DMG)
	rm -rf dist/dmg
	@# On a busy Mac hdiutil can leave its working disk attached. Its lock on the image would
	@# hold up notarytool for good.
	@hdiutil info | awk -v f="$(CURDIR)/$(DMG)" '/^image-path/ { ours = index($$0, f) > 0 } ours && /^\/dev\/disk[0-9]+[ \t]/ { print $$1; ours = 0 }' | xargs -n 1 hdiutil detach
	scripts/sign_app.sh $(DMG)
	scripts/notarize.sh $(DMG)
	@ls -la $(DMG)

test:
	swift test

run: bundle
	open $(BUNDLE)

clean:
	rm -rf .build dist
