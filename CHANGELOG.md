# Changelog

Every release of TailClip, newest first. Each version's section becomes the notes on
its GitHub release, and the hub shows its bullet points when it offers the update.

## [0.35.0] - 2027-01-02

Long texts can be read in full on Android, notifications open TailClip, and many small faults are gone.

### Added
- Android: "Show all" opens a long text in full, and part of it can be selected. The latest image or file can be copied as well as saved.
- Android: an invite or a hub's pairing link can be pasted in the settings, for phones where the scanner doesn't start.
- Mac, Windows and Linux: a click on the notification about a large file opens TailClip, where it can be downloaded.

### Changed
- Windows and Linux: the up and down arrows go on from the recent clips to "Clear" and the menu, and from the end back to the top.
- Windows: the tray menu says "Pause syncing" or "Resume syncing", whichever it does, and the panel shows fewer clips on a small screen.
- Mac, Windows and Linux: TailClip says so when 50 clips are pinned already and no other can be.
- Mac: the menu shows "Copied" after a copy, the keyboard's place is visible, and settings say so when "Open at login" couldn't be changed.
- Android: unpairing a hub asks first, and TalkBack can pin and remove a clip without holding it.
- Web: an opened text can be selected, and the token is hidden again once the devices are closed.

### Fixed
- Android: a faulty list from a device or hub could end the app.
- Android: a download that was removed just as it began could go on for up to 30 seconds.
- Android: after a crash, what was copied next could count as older than the clip before it.
- Mac: VoiceOver said "Pinned" when nothing was.
- Mac: two saves at the same time could leave an extra copy of a damaged file, and pinned texts from an older version were lost if the new file was damaged.
- Mac, Windows and Linux: leaving the group ends the downloads that are waiting.
- Mac, Windows and Linux: files that grow while they are packed no longer make a package that is too large for the other devices.
- Windows: opened from the tray's menu, the panel comes up at the bottom right, not at the top of the screen.
- Windows: very long file names can no longer end in a dot or a space, or become a name that Windows keeps for itself.
- Hub: a copied file or image is sent again if storing it failed the first time, and a second click on "Update" is turned down while the first is at work.
- Web: Enter that ends the writing of a Japanese, Chinese or Korean word reaches the keyboard's input method.

## [0.34.0] - 2027-01-02

Stricter about where your clips go, and easier to use with a keyboard, a screen reader or large letters.

### Security
- Devices are only called at Tailscale addresses. A device in the group could name any other address, and the group's key would have gone there.
- Mac and Android: the connection to an older hub no longer goes through a web proxy, follows no redirect, and waits while Tailscale is off if the hub is on Tailscale.
- Hub: the install scripts only take a plain host name or address from the request, and updates are only downloaded over HTTPS.

### Changed
- Windows and Linux: saving the list of devices no longer copies the latest clip and the pinned texts each time.
- Mac: at most eight files are packed at the same time for other devices. More than that are sent as they are.
- Windows and Linux: Enter downloads a large file that waits, and the arrow keys work from every row of the panel. The welcome window grows with its text, and "Leave group" has to be confirmed again after the settings were closed.
- Mac: ⌘, and ⌘Q work in the menu, and VoiceOver says each button once and tells when a clip is pinned or removed.
- Android: "Clear" is large enough for a finger, and the notice that Tailscale is off comes before the other hints.
- Mac, Windows and Linux: a long device name no longer hides the time or how much of a file is here.

### Fixed
- Mac: a file is still waited for when it is sent again, or when something is sent to this Mac only meanwhile.
- Windows and Linux: if the file with the latest clip or the pinned texts is damaged, what an older version had saved is used.
- Windows and Linux: why an older file couldn't be copied is shown in full.
- Android: removing a clip ends its download right away, even if the other device went silent.
- Android: what was typed to find a clip no longer hides clips after the list was cleared.
- Android: settings say so when the QR code scanner can't start.

## [0.33.0] - 2027-01-02

Lighter state saving on desktop and more resilient multi-file unpacking on Android.

### Changed
- Mac, Windows and Linux: device metadata, the latest clip, and pinned texts are now saved in separate files (`state.json`, `newest.json`, `pinned.json`) so routine updates no longer rewrite megabytes of text on disk. Existing single-file state migrates automatically on startup, and a damaged file is set aside without losing the others.
- Android: multi-file bundles now stay open through a single file handle while unpacking, avoiding repeated opens and surviving cache cleanup mid-unpack.

### Fixed
- Android: reusing a recently downloaded file refreshes its timestamp so cache cleanup does not evict it while it is still active.
- Mac: a device that comes back online via a clip send wakes pending retries right away.

## [0.32.0] - 2027-01-02

Faster file transfers, lighter health checks, and less disk work on every platform.

### Changed
- Mac: downloaded files are checked while they arrive instead of being read back from disk afterwards, saving up to 2 GB of disk reads per large file.
- Mac: incoming requests from different devices now run side by side instead of waiting behind one slow transfer, and saving state no longer blocks the interface or incoming connections.
- Android: bundles of several files unpack straight from TailClip's copy instead of writing a second copy to cache first, and saving the latest clip no longer delays the answer to the sending device.
- Windows, Linux and Android: liveness checks during slow transfers ask peers to skip clip bodies, avoiding repeated multi-megabyte work on long texts.
- Windows and Linux: large compressed clips are packed and unpacked on worker threads so other devices' checks stay fast, and downloading a file now keeps its device marked online.

### Fixed
- A device renamed or moved while a clip is being sent to it no longer reverts to its old name or address when that send finishes.
- Mac: removing or clearing a picture drops its preview from memory right away.

## [0.31.0] - 2027-01-02

See what your recent pictures look like, right in the list.

### Added
- Mac, Windows and Linux: pictures in the list of recent clips have a small preview, as on Android.

### Fixed
- An older picture or file can be copied again as long as it is still where you copied it from, or in Downloads. The Mac used to say that none of your devices has it any more. The others first got it from another device again, which took longer and used data.
- Android, Windows and Linux: a photo that was taken upright is shown upright. It used to lie on its side.
- Mac: a large file is copied again right away if nothing in it has changed. TailClip used to read all of it first, also after each start.
- A picture or file that is sent to you again just after you removed it arrives. It could be deleted together with the one before.
- A clip that you remove at the very moment it is copied again is no longer pasted, or saved to Downloads.

## [0.30.1] - 2027-01-02

A clip that is taken off the list stays away, also while its file is still on its way.

### Fixed
- Removing a clip ends the download of its picture or file, which saves the rest of the data. The file used to arrive all the same, and your other devices could get it from there again.
- A picture or file that you clicked to copy again and then removed or cleared before it was there no longer lands on the clipboard and on top of the list of all your devices.
- A file that was removed while TailClip was still reading it, or saving it to Downloads, is no longer offered to your other devices.
- Mac: in the list that the shortcut opens, a clip is chosen again after the only one that was found is removed.

## [0.30.0] - 2027-01-01

Take a single clip off the list, without clearing all of it.

### Added
- Remove one of your recent clips, such as a code or something private. Its picture or file goes too: TailClip's copy is deleted, and your other devices can't get it from this one any more. Files of your own and those in Downloads stay. It is removed on this device only, and the latest clip and pinned ones stay.
  - Mac: point at the clip and click the ✕. In the list that the shortcut opens, ⌘⌫ removes the chosen one.
  - Windows and Linux: point at the clip and click the ✕, or press Delete on the chosen one.
  - Android: hold the clip and choose **Remove from the list**.

### Changed
- Android: holding a clip opens a menu with **Pin** and **Remove from the list**. It used to pin a text right away.

## [0.29.5] - 2027-01-01

Pinned texts on Android stay pinned, also when the phone's storage is full.

### Fixed
- Android: a text that is pinned or unpinned while storage is full is saved once there is space again, as on the other devices since 0.29.4. It used to be forgotten at the next restart, or as soon as the sync service started again.
- Windows and Linux: what couldn't be saved is also tried again if the computer was too busy to start that the first time.

## [0.29.4] - 2026-12-31

What can't be saved right now is saved as soon as it can be, and no window waits for it.

### Fixed
- Mac, Windows and Linux: what is pinned, renamed or removed while the disk is full, or while another program holds on to TailClip's file for longer, is saved once that is over. It used to be gone after a restart, unless something else changed before. On Windows and Linux, the same goes for the settings.
- Windows: a group's key that turns out to be whole goes back to its place also while a virus scanner looks at it.
- Windows and Linux: when a computer comes back to its old group while you join another one with an invite, the welcome window no longer adds that no devices are online yet.

### Improved
- Windows and Linux: pinning, renaming, removing a device and changing a setting no longer wait for the disk. While another program held on to the file, the window could stand still for up to half a second.

## [0.29.3] - 2026-12-31

What TailClip saves is safer when the power goes out.

### Fixed
- Windows and Linux: a power cut while TailClip saves no longer damages its settings, its pinned texts or the key of its group. The file from before stays until the new one is on the disk.
- Android: the same for pinned texts, when the phone switches off just then.
- Windows: what is saved while a virus scanner or a backup looks at the old file isn't lost. TailClip tries again for half a second.
- Windows and Linux: when a computer comes back to its old group while you set up another one, the welcome window is headed "Back in your group" instead of "You're all set", and says how to leave.

## [0.29.2] - 2026-12-31

TailClip holds on to its group's key when it can't be read, and stays away after you leave a group.

### Fixed
- Windows and Linux: when the key of the group can't be read, TailClip says so, keeps trying, and comes back by itself. It used to look as if it had never been set up, and starting a new group replaced the key.
- Windows and Linux: a new group whose key can't be saved is no longer shown as set up. It would have been gone after a restart.
- Mac, Windows and Linux: after leaving a group, TailClip no longer opens at login with its welcome window. If it did open at login, joining a group turns that on again.
- Windows: leaving a group deletes its key also when another program holds on to it for a moment.
- Windows: Tailscale is found in a folder with a single "%" in its name.
- Mac: a signal while a connection begins doesn't end it.

## [0.29.1] - 2026-12-31

Names of received files stay as they were, and can't pretend to be something else.

### Fixed
- Mac: received files keep names with joined emoji or Persian letters in them: "👨‍👩‍👧 trip.png" was saved as "👨_👩_👧 trip.png".
- Android, Windows and Linux: a received file's name can't hide what kind of file it is. Characters that nobody sees, or that turn the text around, are replaced with "_", as on the Mac.
- Windows: finding Tailscale outside of its usual folder no longer starts another program, and works when the folder has letters like "ö" in its name.
- Windows: received files called "COM¹" or "CONIN$", which Windows keeps for itself, are saved with a "_" in front.
- Mac: what couldn't be read of the saved settings is set aside once, also when it is saved twice at the same moment.

## [0.29.0] - 2026-12-31

Files you receive are never lost to another of the same name, and keep their own names.

### Changed
- Android: lists go on behind the bar at the bottom of the screen.
- Android: with very large letters, most buttons in Settings are below their text instead of beside it, which leaves the text the whole width.
- Mac: in Settings, each explanation is part of the setting it belongs to, and the window is shorter.

### Fixed
- Received files with the same name are all kept, also when several come at once: "screenshot.png", then "screenshot (2).png". The older Linux agent replaced the first one.
- Several files copied together are always unpacked, also when two such copies with files of the same names arrive at once. One could be left as a ZIP, or its files taken for the other's.
- Files keep their names on the way through a hub: "Q3, final & signed.pdf" arrived as "Q3_ final _ signed.pdf".
- Web app: in dark mode, the chosen tab under "Add a device" is the bright one.
- Windows and Linux: Tailscale is found wherever it was installed.
- Android: messages after sending show above the keyboard, not behind it. On a phone held sideways, so does what a search finds.
- Android: "Clear" above the recent clips is large enough for a finger.
- The older Linux agent shows "&" in the name of a received file as it is.
- Android: messages after sharing are short enough to be read whole.
- Android: a text that waits for your devices to come back no longer stays in the text box as if it hadn't been sent.

## [0.28.0] - 2026-12-30

Copies arrive two to three times sooner, and TailClip does less work. Devices with an older version keep working with this one.

### Changed
- What you copy arrives sooner: a short text in about a third of the time, and long texts and small pictures too. Long texts, and files that shrink, take far fewer bytes on the way.
- Web app: the first visit loads a small part of what it did, with small pictures in the list.
- Smaller downloads: half the size on Android, and a quarter less on a Mac.
- Linux: TailClip gives memory back after large clips.
- Mac: a copy is noticed sooner, and search in the recent clips is instant.
- The welcome's last step says what is still missing, such as Tailscale, the port or the firewall. On Windows and Linux, TailClip also tells whether Tailscale isn't installed, is off, or doesn't answer.
- The apps say why an image or file can't be copied yet, and tell "no devices online" from "no other devices".
- Easier to use with a keyboard and a screen reader, in all apps and the web app.

### Fixed
- Windows and Linux: TailClip reconnects within seconds if Tailscale isn't ready yet after a start or sleep, and its window no longer freezes while Tailscale is slow.
- A damaged settings file no longer makes a computer forget its devices and pinned texts. The old file is kept, and TailClip tells you where.
- A copy you make just as a clip arrives stays, a clip that comes right after a password arrives, and of two clips the newer one wins.
- Leaving a group deletes TailClip's own copies of pictures and files, and nothing is sent any more after that. **Clear** deletes the copies too.
- Android keeps the newest file for devices that were away, and fetches a damaged file again.
- A computer set up from a copy of another one's disk syncs as a device of its own.
- An invite that a mail or chat broke over several lines can be pasted.
- Linux: a copy isn't lost when another app hangs.
- Windows and Linux: "Remove" stays with its device when the list of devices changes.
- Mac: devices of another Tailscale user no longer show as offline, and files still arrive after TailClip's folder was deleted.
- Search finds "İstanbul" by "istanbul", and accented file names from a Mac on Windows and Linux.
- Device names can have any letters, and accents in file names are kept.
- Hub: a device that fell behind gets the newest clip, one damaged entry no longer empties the history, and a full disk during an update leaves nothing broken.
- 0.x agents: what you copy while the hub is away is sent once it is back.

## [0.27.0] - 2026-12-25

### Added
- Linux: a keyboard shortcut opens your recent clips from any app. Turn on **Open TailClip with a shortcut** in Settings, and your desktop asks which keys to use. For KDE Plasma, GNOME 48 or later, and Hyprland, where the keys go in its configuration.
- Mac: opened from its disk image, TailClip offers to move itself to Applications. From the image it couldn't open at login or update itself.

### Fixed
- Linux: on Wayland, the panel you open with a shortcut of your desktop (`tailclip-app --panel`) gets the keyboard on desktops that otherwise keep it from a window that opens by itself.
- Mac: TailClip starts even if macOS's icon service doesn't answer. It used to hang before its first window.

## [0.26.0] - 2026-12-25

### Added
- Mac and Windows: turn off sending for the apps you choose. What you copy in them stays on that computer, as a password from a password manager does. The apps you copy from are listed in Settings, under **Apps** on a Mac and **Send copies from** on Windows.

## [0.25.0] - 2026-12-25

### Added
- Mac and Windows: TailClip can paste the clip you choose straight into the app you are in. Turn on **Paste the clip you choose** in Settings, under the shortcut that opens your recent clips. macOS asks you to allow it once.
- Mac, Windows and Linux: when something you copied wasn't sent, TailClip says so and why: a text over 8 MB, a file over 2 GB, files and folders over 150 MB together, or a file it can't read.

## [0.24.0] - 2026-12-25

### Added
- Android: files you share are sent in the background. You can go on using the app you shared them from; before, it seemed to be stuck until all files were sent, and leaving it cut them off.
- A PNG file you copied on another device can be pasted into a folder, on Mac, Windows and Linux. Before, only other apps could paste it, as a picture.
- Mac: opening TailClip again while it runs shows your recent clips, for when its icon is hidden behind the notch.
- TailClip tells you when a file couldn't be saved, or a text is too long for Android's clipboard.

### Fixed
- Mac: a Mac that starts TailClip at login or from Finder looks for your other devices through Tailscale again. Tailscale's app could take the question for a request to open.
- Mac: with two Macs that share a clipboard through iCloud, a copy no longer comes back from the other Mac without the formatting of the app it was copied in.
- Mac: if macOS doesn't hand over the key of your group, TailClip says so and tries again. Before, it looked as if it had never been set up.
- A spreadsheet cell with only a link or a file path in it is sent as text and not as a picture.
- Windows: a clip that arrives while another app holds on to the clipboard is put there as soon as that app lets go. It used to be lost.
- Windows and Linux: files are saved in your own downloads folder if you moved it or if it has a name in your language.
- Windows and Linux: the tray icon opens the setup again if you closed it before joining a group.
- Windows and Linux: a new device name counts without pressing Enter, and TailClip says so when something else uses its port.
- Windows: the tray icon comes back if Windows was too busy to show it at login.
- Linux: TailClip starts again after the desktop has crashed, opens in the right place on a rotated Hyprland screen, and says what to add to the configuration of sway or Hyprland to open it at login.
- Android: Tailscale going off twice in one night no longer counts as your choice, which left the phone offline.
- Android: a file whose name was already taken more than 30 times is saved. It used to disappear.
- Android: a new device name is kept when you leave Settings with the back gesture, what you are typing stays when you open Settings, and **Send** stays visible with large letters.
- An automatic update that was cut off while downloading is tried again, and waits if you come back in the meantime.
- Better names and announcements for screen readers on Mac, Windows and Linux.

## [0.23.0] - 2026-12-25

### Added
- Pin a text that you paste often, such as an address or a standard reply. It stays above your other clips and is still there after a restart. On a computer, click **Pin** below the latest clip or the pin on an older one, or press Ctrl+P (⌘P on a Mac) in the panel. On Android, tap the pin next to the latest clip, or hold an older one. **Clear** leaves pinned texts alone.

Pinned texts are saved on the device where you pinned them. Everything else in the list is still only kept in memory.

## [0.22.0] - 2026-12-25

### Added
- Android can send to one device only. Its share sheet shows your devices next to TailClip: tap **Office PC**, and a photo or a video goes to that computer and leaves the clipboards of the others alone. Hold TailClip's icon on the launcher to send what is on the clipboard to one device.

Both devices need this version; one that is older isn't offered. **TailClip** in the share sheet still sends to all of them.

### Fixed
- An image or file now arrives if you copy it again after the first try failed. Before, the second try could end the first one and do nothing itself.
- Android: when Tailscale is closed during the night, TailClip turns it back on. It could take this for your own choice and leave it off, so the phone stayed offline until you opened Tailscale.
- Mac, Windows and Linux: in the panel, a clip that arrives while you choose one no longer moves the choice to another row.
- Mac: something you copy goes out right away, also while a large file you copied before is still being read.
- Mac: a file over 150 MB always waits until you download it. Right after a picture or another file it came by itself.
- Mac: a clip that is sent to you a second time replaces a password you copied in between.
- Mac: copying an earlier large file again says so if there isn't enough space for it.
- A file you edited after copying it is no longer offered to your other devices, which fetched it over and over for nothing.
- Windows and Linux: the log no longer has the first words of what you copied in it.

## [0.21.0] - 2026-12-25

### Added
- Find an older clip by typing: open the panel with your keyboard shortcut and type a few letters of the text or the file's name. On Windows and Linux this also works in the panel you open from the tray icon, and Android has a search field above the earlier clips.
- Shift+Return (Shift+Enter) in the panel copies a text without its formatting.

### Changed
- TailClip remembers your last 50 clips instead of 10. As before, they are only kept in memory: at most 4 MB of text, and nothing on disk.

### Fixed
- Windows and Linux: the panel shows the symbols next to **Settings** and **Quit TailClip** again. Not every system has these characters, so they are drawn now.

## [0.20.0] - 2026-12-25

### Added
- Text keeps its formatting: bold, colours, links, lists and tables arrive as they were copied, between Macs, Windows, Linux and Android. Before, only the plain text went along. Both devices need this version. To paste without it, use your app's **Paste and Match Style** or **Paste as plain text**.
- What you share from an Android app to TailClip keeps its formatting too, if that app passes it on.

Text longer than 200 KB still goes as plain text, and so does everything through a 0.x hub.

## [0.19.0] - 2026-12-25

### Added
- A keyboard shortcut opens your recent clips from any app: choose one with the arrow keys, press Return, and paste. Pick the keys in **Settings › General** on a Mac or on Windows; it is off until you do. On Linux, set up a shortcut in your desktop's settings that runs `tailclip-app --panel`.
- In the Windows and Linux panel, Enter copies the latest clip and the down arrow goes to the ones before it. Before, that took the mouse or several presses of Tab.

### Fixed
- Windows and Linux: Escape closes the panel again after you pressed **Download** with the keyboard or a screen reader. The button went away and took the keyboard with it.

## [0.18.0] - 2026-12-25

### Added
- A device you no longer have can be taken off the list: **Settings › Devices › Remove**. Before, it stayed there as offline for good, unless you left the group. If the device connects again, it is back on the list.
- The Android app lists your devices by name, with their version and whether they are online. Before, it only said how many there are.

## [0.17.0] - 2026-12-25

### Added
- Files up to 2 GB can be sent. One over 150 MB isn't fetched by itself: your other devices say that it is there and have a button to download it. Before, such a file wasn't sent at all.
- The list of recent clips shows how much of a large file has arrived when you copied something else meanwhile.

### Fixed
- Android: the phone stays awake until a file has gone through, with the screen off too.
- Mac: a file on a disk that is pulled out while another device fetches it can't crash TailClip.

## [0.16.0] - 2026-12-25

### Added
- The apps show how much of a large file has arrived.

### Changed
- An image or file that is cut off halfway goes on where it stopped, also from another device that has it. Before, it started over. Both devices need this version.
- Mac: a large file on a slow connection is no longer given up on after 10 minutes.

### Fixed
- A device on a slow connection showed as offline after you sent it a very long text.

## [0.15.0] - 2026-12-25

### Added
- Android: when Tailscale is off, TailClip's notification has a button that turns it on.

### Changed
- Android: if Tailscale goes off while the screen is off, TailClip turns it on again. Before, it took this for someone switching Tailscale off, and nothing synced until the phone restarted.
- The apps look for updates in a way GitHub doesn't limit. Where many devices share one internet address, the check could fail with "Couldn't check for updates".

## [0.14.0] - 2026-12-25

### Added
- Android: select text in any app and choose TailClip in the menu over it to send it, without copying it first. In some apps the entry is under ⋮.
- Android: "Send clipboard" is also in TailClip's notification, and in the menu when you hold the app's icon.
- Mac, Windows and Linux: click the notification of an image or file that arrived to see it in its folder.

### Fixed
- Windows: "Show in Folder" opened Documents instead for a file with a space in its name.

### Changed
- Windows on ARM: an app installed with the x64 installer updates to the ARM version, which runs faster.

## [0.13.0] - 2026-12-25

### Added
- Windows: a notification when an image or file has arrived from another device, as on the other systems, and when something couldn't be sent or copied again.

### Changed
- An image or file whose device went to sleep right after the copy arrives as soon as that device is back, for up to a day. Before, TailClip tried less and less often and gave up after about 20 minutes.
- Android: a large file that has to wait isn't fetched over mobile data in the meantime, unless you allowed that. It arrives once the phone is on Wi-Fi.

### Fixed
- An update that installs itself waits only while a file is really on its way, not while its device is asleep.

## [0.12.0] - 2026-12-25

### Fixed
- Windows and Linux: change a folder or files that came from another device and copy them again, and the change is sent. Before, nothing happened.
- An image or file that was on its way when your computer or phone restarted, or when TailClip updated itself, still arrives after the restart.
- An update that installs itself waits until files on their way have arrived.
- Copying a large folder no longer replaces something newer that you copied on another device while the folder was being packed.
- A file that TailClip can't read no longer keeps back the others you copied or shared with it. TailClip says how many it left out, and Android no longer blames your connection for it.
- Several files and folders that come through a hub are unpacked instead of being saved as a ZIP file.
- Files close to the limit of 150 MB together were sent but turned down by the other devices. They now count the same way on both sides.
- Android: updates that install themselves don't use mobile data, unless you allowed downloads on mobile data, and wait an hour after a download that broke off.
- Linux: folders with names that differ only in upper and lower case arrive as a folder, not as a ZIP file.

### Security
- Mac: a file name made up on another of your devices could put a file one folder above Downloads/TailClip.
- Windows and Linux: unpacking can't replace a file that appears under the same name in that moment.

## [0.11.0] - 2026-12-24

### Added
- TailClip can update itself without a click. Switch on "Install updates automatically" in Settings on a Mac, a Windows PC or a phone with Android 12 or later. It waits until you aren't using the device, and is off until you switch it on. Linux still asks for your password.
- Android: a notification when an update waits for your answer.

### Fixed
- Linux: updating from the app works on small systems too: on openSUSE Tumbleweed without `awk`, and on Debian and Ubuntu without the `ca-certificates` package, which TailClip's package now brings along.

## [0.10.0] - 2026-12-24

### Changed
- Android: photos and files that you share or pick together arrive together, so you can paste all of them at once on a computer, up to 150 MB. Before, they arrived one by one and only the last could be pasted. A device with a version older than 0.9.0 gets a ZIP file.
- Android: a folder and several files have their own icons in the list of clips.

## [0.9.0] - 2026-12-24

### Added
- Copy several files, or a whole folder, on a Mac, Windows or Linux computer and paste all of it on another one. Up to 150 MB together. Phones save the files to Download/TailClip. Before, only the first file was sent, and folders not at all. A device with an older version of TailClip gets a ZIP file.

## [0.8.0] - 2026-12-24

### Added
- When the latest clip is a web address, every app has a button that opens it. Copy a link on your phone and open it on your computer, or the other way round.

### Changed
- Windows: Settings opens in the middle of the screen and fits on low screens. It used to reach below the taskbar on some laptops.
- Windows: links and folders open at once, without starting PowerShell first.

## [0.7.0] - 2026-12-24

### Added
- One click updates TailClip on every system. The app downloads the new version, checks it and restarts itself. On Android the phone may ask first, and on Linux the system asks for your password. This works from this version on, so install this one yourself.

### Fixed
- A new version is still offered after the app restarts. The notice used to be gone for up to 6 hours.

## [0.6.0] - 2026-12-24

Windows and Linux: earlier versions couldn't check for updates, so download this one yourself once.

### Added
- Every app lists your last 10 clips. Pick an older one to copy it again on all your devices. The list is kept in memory only and is gone when the app quits.
- Linux: TailClip works on GNOME, the default on Ubuntu and Fedora, and on X11 desktops such as Xfce, Cinnamon and MATE.
- Linux: an RPM package for Fedora and openSUSE, for x86_64 and ARM.
- Windows on ARM: an installer of its own, so TailClip runs without emulation.
- Mac: TailClip runs on Intel Macs, and on macOS 14 and later.
- Android: when the phone or TailClip restarts and Tailscale is off, TailClip turns Tailscale on, so syncing works after a reboot without opening either app. It does the same if the phone closes Tailscale to save battery. If you turn Tailscale off yourself, it stays off until the phone restarts. Settings has a switch for this.
- Android: the app says when Tailscale is off and turns it on with one tap. The new "Start with your phone" settings lead to what Oppo, OnePlus, Samsung and other phones need to keep apps running.
- Mac: copied JPEG, HEIC, GIF and WebP pictures sync too.

### Changed
- Spreadsheet cells and text from slides arrive as text, not as a picture of them.
- Windows and Linux: starting TailClip while it's already running opens its window. On a Linux desktop without a tray, that is how to reach it.
- Windows and Linux: a hub on your tailnet is only called through Tailscale, and never through a web proxy.
- Android: copying several files sends all of them, not only the first.
- Mac: **Copy Invite** marks the invite as private, so clipboard managers that respect the mark don't keep it.
- Mac: while syncing is paused, TailClip no longer checks the clipboard.
- Hub: long texts take far less memory and disk. The history keeps at most 32 MB of text, and always the newest clip.
- Hub: on a computer without a desktop, it no longer starts a program every two seconds.

### Fixed
- Windows and Linux: checking for updates works. It failed every time before.
- Linux: copies are noticed again on current KDE Plasma.
- Windows and Mac: something you copy just as a clip arrives from another device is no longer lost.
- Mac, Windows and Linux: a file that arrives late no longer replaces a password you copied in the meantime.
- Mac, Windows and Linux: **Copy File** works after a restart.
- Windows and Linux: when a device stops partway through sending a file, another one that has it is asked after 30 seconds.
- Windows and Linux: the connection to a hub no longer drops every 70 seconds, and large files no longer fill the memory on their way to or from it.
- Windows: a device that was removed from the group is told so. It used to look like a broken connection.
- Windows: the app no longer needs the Visual C++ runtime to be installed.
- Mac: an image or file that didn't arrive can be copied again on its device, and one that arrives late no longer replaces something newer on your other devices.
- Android: something copied again on another device reaches the phone's clipboard even if the phone had received it before.
- Linux: updating the package restarts TailClip if it was started at login. This works from this version on, so log out and in once after installing it.
- Mac: after sleep, or when Tailscale comes back, the Mac finds your devices sooner and keeps trying to receive.
- Mac and Android: after leaving a group, nothing from it can turn up in the next one.
- Android: after a restart, the phone keeps looking for your devices for several minutes. If Tailscale was slow to connect, it used to wait until the screen came on or the app was opened.
- Android: if the phone closes TailClip for good to save battery, it starts again within about a quarter of an hour. If Android doesn't allow that, a notification says so.
- Android: a clip in the list no longer shows the picture of another one.
- Hub: something copied on its computer right after a clip arrived is sent too, and clipboard sync comes back when the desktop restarts under another name.

## [0.5.0] - 2026-12-22

### Added
- Android: images and files sync directly between the phone and your computers, both ways, without a hub. Until now that only worked for text.
- Linux: a notification when an image or file arrives, like on the Mac.

### Changed
- A device that was asleep or offline gets the newest clip as soon as it, or any other device, notices it's back. Before, it could miss a clip until the next one was copied.
- An image or file whose device is briefly unreachable is fetched once that device is back, and from any other device that already has it. Devices still have recent files to hand out after a restart.
- Copies arrive faster. A Mac in use notices a copy within about a fifth of a second, where it took up to two thirds, and sends long text without waiting for the disk. Windows and Linux send a tenth of a second sooner. While nobody is at the Mac, it looks for copies once a second.
- A hub that is slow or off no longer holds up pasting an image or file.
- Windows and Linux: after the network drops or changes, the app catches up with the other devices within seconds of being back.
- Mac: the panel opens at once when the latest clip is a very long text or a large screenshot. Several MB of text used to freeze it for seconds.
- Windows and Linux: reading a large copy no longer freezes the app's windows, and closed windows are no longer kept up to date in the background.
- Less work in the background: computers ask Tailscale who is online every 5 minutes instead of once or twice a minute, unless a device went missing within the last hour. Opening the app asks right away. On Linux that no longer starts a program.
- Android: the app talks about your devices instead of a hub, and asks before leaving the group.
- The Mac, Windows and Linux apps check for a new version every 6 hours while they run, not only when they start.
- Devices call each other only through Tailscale, never through a web proxy or, with Tailscale off, over another network.
- Mac: requests without the group's key are turned away before their contents are read, and idle connections are limited, so another device on the tailnet can't fill the Mac's memory or keep your devices out.
- Mac: the clipboard isn't read until this Mac is in a group, so macOS doesn't ask about clipboard access before the welcome window has explained it.
- Mac: the panel says "No devices online" when your devices are known but offline, and VoiceOver names the menu bar item.
- Android: opening the app looks for your devices right away, and the app opens faster when the latest clip is a very long text.
- Android: TalkBack reads each switch in Settings together with its name and description.

### Fixed
- Text longer than about 2 MB reaches your other devices, up to 8 MB. Before, it was turned down and the device was shown as offline.
- Android: a connection that broke off or sent something unexpected no longer closes the app, and neither does very long text.
- Android: the keyboard no longer covers the field for pasting an invite.
- Mac: large files no longer break off after 15 seconds on a slow connection.
- Windows and Linux: a JPEG from another device is pasted as a file instead of as a broken picture, and a file that arrives late no longer replaces something you copied since.
- A device that had been set up before could list itself as another device that never comes online, and tried to reach it with every copy. Such entries are removed.
- Linux: something you copy within half a second of receiving a clip is sent as well. It could be mistaken for the clip that had just arrived.
- Linux: an app that stops responding while you copy from it no longer freezes TailClip, and a malformed file link on the clipboard no longer closes it.
- Linux: images and files kept for other devices are readable only by your user.
- Linux: **Leave group** asks first. It used to remove the group key at the first click.
- File names from other devices are cleaned before saving.
- Mac: a malformed request from a device on your tailnet could close the app, without the group's key. It is turned down now.
- Mac: **Copy Invite** no longer sends the invite to your other devices and a paired hub as if you had copied it.
- Mac, Windows and Linux: while a new image or file hasn't arrived, the panel no longer shows the previous one in its place, and **Copy File** waits until the file is there.
- Mac: with **Sync images and files** off, there is no "Too large to download automatically" notification for every image or file.
- Mac: "Tailscale isn’t installed" goes away once Tailscale is installed, without restarting TailClip.
- Mac: leaving the group also forgets a paired hub.
- Windows and Linux: devices reach each other even when `HTTP_PROXY`, `HTTPS_PROXY` or `ALL_PROXY` is set.
- Windows and Linux: started while Tailscale is off, the app receives clips once Tailscale is on. It used to stop trying after 30 seconds and then only sent.
- Windows and Linux: a connection from a device that fell asleep partway is closed after 15 seconds instead of staying open.
- Windows and Linux: **Stop using the hub** stops at once. Text from the hub kept arriving until TailClip was restarted.
- Windows and Linux: the switches in Settings follow what you change elsewhere, such as pausing from the tray, and the sections stay together in a tall window.
- Windows: pictures with transparency or in shades of grey from another device paste correctly, and text is written as patiently as pictures when another program holds the clipboard.
- Linux: on Sway the panel stays a small floating window every time it opens. From the second opening it was tiled across the screen.
- Linux: the tray icon appears when the bar starts after TailClip, as it can at login. Before, TailClip opened Settings and never showed an icon.
- Linux: TailClip starts at once on a desktop whose portal is slow or broken. It used to sync nothing until the portal gave up.
- Linux: a picture from another device can be pasted by tools that take the first format on the clipboard, such as a plain `wl-paste`. Half the time they got nothing.
- Linux: the app no longer closes when the terminal it was started from is closed.
- Android: a phone that joined while the inviting computer was asleep or out of reach finds it once it's back. Before, it stayed on "Can't reach your devices" until the app was restarted.
- Android: turning the phone no longer clears what you typed or closes Settings, and no longer sends something twice when it happens during a share.
- Android: after notifications were refused twice, **Allow** opens Android's notification settings instead of doing nothing.
- Android: an invite pasted with a space or line break inside is accepted, and a phone that joined with one on 0.4.1 keeps working after the update.
- Hub: files with accented or non-Latin names download again, `.json` files are sent as files, and very long names keep their extension.
- Hub: a file that is still uploading when something else is copied is no longer lost, and one that couldn't be written completely is refused instead of stored cut short.
- Hub: started before Tailscale is connected, it begins listening on its own once Tailscale is up.
- Hub: `tailclip update` tries again after a failed update, and two update requests at once can't overwrite the copy that `--rollback` restores.
- Web app: it says when the hub can't be reached, reconnects by itself, catches up when you return to it on a phone, and says so when Copy, Delete or Clear history didn't work.

## [0.4.1] - 2026-12-18

### Changed
- Linux: the tray icon is a monochrome glyph like the Mac's menu bar icon, white or black to follow the desktop's dark or light mode. Clicking it opens the same panel as on Mac and Windows; on Hyprland the panel floats right under the icon. Right-click shows a short menu.

### Fixed
- Linux: windows now carry the app ID "tailclip", so docks and window rules recognize them.

## [0.4.0] - 2026-12-17

### Added
- TailClip for Mac: a menu bar app, 1.4 MB and signed and notarized. It shows the latest clip and needs about 0.1% of a CPU core while idle, where the Python agent needed about 14%. It syncs peer to peer over Tailscale, and can also pass clips to and from a 0.x hub while other devices still use one.
- TailClip for Windows: a notification-area app with a flyout (latest clip, pause, add a device, settings), event-driven clipboard syncing of text, images and files, and the same hub bridge. It uses 23 MB of memory and no CPU while idle.
- TailClip for Linux (Wayland): a tray app with the latest clip, pause, add a device and settings in its tray menu. It watches the clipboard in-process through the data-control protocol, with no wl-paste processes, using 23 MB of memory and almost no CPU while idle.
- Installers: a drag-to-Applications disk image for Mac, a per-user setup program for Windows (no admin prompt), and Debian and Arch packages for Linux that open TailClip's port to your tailnet in the firewall. Each app's update check links to its own installer.
- No hub needed: the new apps find each other over Tailscale and sync directly. The Android app joins by scanning a code from any of them. A 0.x hub still works alongside, for devices you haven't moved yet.

## [0.3.0] - 2026-12-17

### Added
- An Android app. Text from your computers lands on the phone's clipboard while the app sits in the background; images and files are saved to Download/TailClip, with a notification.
- Share a photo, link, text or file to TailClip from any Android app.
- A Send clipboard tile in Android's Quick Settings sends what you just copied.
- Pair the app by scanning the QR code under Devices, Phone in the web app.
- The app checks GitHub for new versions and links to the download.

### Changed
- The Phone tab in the web app points Android users to the app.
- Devices marks an Android app that's older than the hub as out of date.

## [0.2.2] - 2026-12-17

### Added
- `tailclip rotate-token` replaces the hub's token, for when it may have leaked. Devices paired with the old token stop syncing until you pair them again.

## [0.2.1] - 2026-12-17

### Fixed
- The hub no longer writes the pairing link, which includes your token, to its log. Run `tailclip pair` to see it.
- The hub's token folder, history and stored files are readable only by your user.
- `TAILCLIP_NOTIFY_SEND` works as another name for `TAILCLIP_NOTIFY`.

## [0.2.0] - 2026-12-17

### Added
- The hub checks GitHub for new releases every 6 hours and offers them in the Devices panel. **Update hub** downloads the build for your machine, checks it against the release's SHA256SUMS, swaps it in and restarts. `tailclip update` does the same from a terminal.
- Mac and Windows agents update themselves from the hub after it updates, so one click updates every device.
- Release builds: static Linux binaries for x86_64 and ARM64. Installing the hub no longer needs Rust: download one file and run `tailclip-rs --install`.
- Scan a QR code to pair a phone.
- The Devices panel shows each device's agent version and marks ones that are out of date.
- `tailclip-rs --rollback` puts back the version an update replaced.

### Changed
- The web app, agents and installers are built into the hub binary, so an update replaces everything at once.
- Passwords copied from a password manager that marks them as private (1Password, KeePassXC and most others) stay on the device they were copied on.
- Received files never overwrite a different file with the same name in `Downloads/TailClip`; the new one is saved as "name (2)".
- Copied images without a file name are named after the time they were copied, like "Screenshot 2026-12-17 at 14.05.09.png".
- Clearer notifications on macOS and Linux.

### Fixed
- The Mac agent re-read the whole clipboard twice a second and could send the same image twice.
- The Mac agent sent whatever was on the clipboard when it started, which could replace a newer clip from another device.
- A file sent through TailClip could run as a web page on the hub when opened in a browser. Files now always download, except images.
- Only one Windows agent runs at a time.

## [0.1.0] - 2026-12-17

First release: the hub with its built-in Wayland agent, the Mac, Windows and Android clients, and the web app.
