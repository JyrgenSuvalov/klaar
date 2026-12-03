# Installation

Download the latest DMG from the
[Releases page](https://github.com/JyrgenSuvalov/klaar/releases),
mount it, and drag `Klaar.app` to `/Applications`. On first launch, Klaar
walks you through installing its audio driver behind a single macOS admin
prompt — no Terminal required.

> **A Mac restart is required after install.** Once the driver bundle is on
> disk, macOS only loads it into a fresh `coreaudiod` instance, which means
> a reboot. Klaar surfaces a **Reboot Required** dialog with a one-click
> **Reboot Now** button. You can choose **Later** and reboot on your own
> schedule — until you do, the tray icon shows an orange overlay and the
> audio engine stays paused. Total time from first launch to your first
> Zoom call: ~5 minutes including the reboot.

After installation, select **Klaar** as your microphone in Zoom, Google
Meet, FaceTime, Slack, Teams, Discord, or any other app.

## First launch — getting past Gatekeeper

Klaar is distributed with an ad-hoc signature rather than an Apple Developer
ID, so macOS Gatekeeper will block the first launch. The exact override
flow depends on your macOS version:

- **macOS 14 (Sonoma) and earlier** — right-click `Klaar.app` in
  `/Applications` and choose **Open**, then confirm **Open** in the warning
  dialog.
- **macOS 15 (Sequoia) and later** — double-click the app once (it will be
  blocked), then open **System Settings → Privacy & Security**, scroll to
  the bottom, and click **Open Anyway** next to the Klaar entry. Confirm
  with your Mac password.

You only do this once per install. Subsequent launches open normally.

Prefer the command line?

```bash
xattr -dr com.apple.quarantine /Applications/Klaar.app
```

strips the quarantine bit and skips the Gatekeeper dance entirely.

## Uninstalling the driver

The DMG includes `uninstall.command` at its root. Like the app, the script
isn't signed with a Developer ID, so Gatekeeper blocks it the first time you
double-click it from a downloaded DMG. Either:

- run it from Terminal, which skips the Gatekeeper check:

  ```bash
  bash /Volumes/Klaar/uninstall.command
  ```

- or double-click it once (it will be blocked), then use **Open Anyway**
  in **System Settings → Privacy & Security** (macOS 15 and later) or
  right-click → **Open** (macOS 14 and earlier), as for the app above.

Enter your Mac password when prompted. The script only deletes
`/Library/Audio/Plug-Ins/HAL/Klaar.driver`; you can do the same yourself
with `sudo rm -rf /Library/Audio/Plug-Ins/HAL/Klaar.driver`.

> **Restart your Mac afterwards.** macOS keeps the driver loaded until
> then, so **Klaar** stays in your apps' microphone lists until you reboot.

## Updates

Klaar checks GitHub for new releases automatically — shortly after
launch, shortly after your Mac wakes from sleep, and every few hours while
it runs. A 24h freshness cache keeps it to about one network call a day; a
check that fails (say, Wi-Fi still connecting) is retried a few minutes
later rather than the next day. When a newer stable release is found, a
dismissible banner appears in the main UI linking to the release page, and
the tray menu shows an "update available" item.

You can also trigger a check on demand from the tray menu via
**Check for Updates…**. Manual checks bypass the cache and surface their
result — *up to date*, *update available*, or *error* — in a dialog over
the main window so you get immediate feedback. Dismissed update banners
stay dismissed per release tag, so a fresh tag will re-surface the banner.

There's no auto-installer — to update, just download the new DMG from the
[Releases page](https://github.com/JyrgenSuvalov/klaar/releases) and drag
the new `Klaar.app` over the old one.

If the new version ships a newer audio driver, Klaar offers to update the
driver on launch. When the installed driver still works with the new app
the update is optional — choose **Not Now** to keep the current driver
until the next time you launch Klaar. When it doesn't, Klaar asks you to
update before continuing. Either way the update takes an admin prompt and
a restart, as on first install.
