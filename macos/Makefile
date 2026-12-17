# TailClip for Mac. `make` builds and signs dist/TailClip.app; `make dmg` also makes a
# notarized disk image (needs NOTARY_PROFILE, see scripts/notarize.sh).
APP := TailClip
BUNDLE := dist/$(APP).app
# The app shares TailClip's version (repo root VERSION); build number = 0.4.0 -> 400.
VERSION := $(shell cat ../VERSION)
BUILD_NUMBER := $(shell echo $(VERSION) | awk -F. '{print $$1*10000+$$2*100+$$3}')
DMG := dist/$(APP)-$(VERSION).dmg

.PHONY: all build bundle dmg test run clean

all: bundle

build:
	swift build -c release

bundle: build
	rm -rf $(BUNDLE)
	mkdir -p $(BUNDLE)/Contents/MacOS $(BUNDLE)/Contents/Resources
	cp .build/release/$(APP) $(BUNDLE)/Contents/MacOS/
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
	scripts/sign_app.sh $(DMG)
	scripts/notarize.sh $(DMG)
	@ls -la $(DMG)

test:
	swift test

run: bundle
	open $(BUNDLE)

clean:
	rm -rf .build dist
