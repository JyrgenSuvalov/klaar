#!/bin/bash
# Klaar — manual driver uninstaller shipped in the DMG.
#
# Double-click this file from the mounted DMG to remove the Klaar
# Virtual Audio Driver from `/Library/Audio/Plug-Ins/HAL/`. You'll be asked
# for your Mac password; this is macOS confirming a privileged file deletion.
#
# The audio daemon (coreaudiod) keeps the driver loaded until the Mac
# restarts; after that, communication apps no longer see "Klaar" as a
# microphone. We deliberately don't restart coreaudiod here: Klaar never
# restarts it on install or uninstall, because restarting it after a HAL
# plug-in change can leave it spinning until a reboot anyway.
#
# Reinstall by launching Klaar again — it'll offer to put the driver back.

set -e

echo "Klaar — remove the virtual audio driver"
echo "---------------------------------------------"
echo
echo "This will delete /Library/Audio/Plug-Ins/HAL/Klaar.driver."
echo

sudo rm -rf /Library/Audio/Plug-Ins/HAL/Klaar.driver

echo
echo "Done. The Klaar driver has been removed."
echo "Restart your Mac to finish: the Klaar microphone stays visible to"
echo "apps until you do."
echo
read -n 1 -s -r -p "Press any key to close."
echo
