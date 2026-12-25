#!/bin/sh
# ammonite-splash 0.1.11 (#39): preload safe built-in hardware drivers BEFORE ammonite-splash starts,
# so the display and the sound cards are up when frame 1 paints and the chime starts.
# Run from the dracut pre-udev hook (before systemd-udevd) and from the initramfs-tools init-top script.
# 0.1.15: dracut sources pre-udev hooks, so early exits use 'return 0 2>/dev/null || exit 0'
# (return when sourced, exit when executed) instead of a bare 'exit 0' that ended dracut-pre-udev.
#
# ALLOWLIST ONLY. For each present PCI/USB/HID device, resolve its modalias with "modprobe -R" and
# load the driver only if it is on the safe list below. Storage/RAID/HBA/ZFS drivers (mpt3sas, mpt2sas,
# megaraid_sas, ahci, nvme, usb-storage, uas, zfs, spl, md_*, dm_*, scsi_*) can never match.
[ -r /etc/default/ammonite-splash ] && . /etc/default/ammonite-splash
[ "${AMMONITE_SPLASH_PRELOAD:-yes}" = yes ] || { return 0 2>/dev/null || exit 0; }
command -v modprobe >/dev/null 2>&1 || { return 0 2>/dev/null || exit 0; }

SAFE=" amdgpu i915 xe nouveau radeon \
snd_hda_intel snd_usb_audio snd_intel8x0 snd_ens1371 \
xhci_pci ehci_pci usbhid hid_generic ${AMMONITE_SPLASH_PRELOAD_EXTRA:-} "
SAFE=$(printf '%s' "$SAFE" | tr '-' '_')

loaded=""
for f in /sys/bus/pci/devices/*/modalias /sys/bus/usb/devices/*/modalias /sys/bus/hid/devices/*/modalias; do
    [ -r "$f" ] || continue
    cands=$(modprobe -R "$(cat "$f")" 2>/dev/null | tr '-' '_')
    has_amdgpu=0
    for m in $cands; do [ "$m" = amdgpu ] && has_amdgpu=1; done
    for m in $cands; do
        case " $SAFE " in *" $m "*) ;; *) continue ;; esac
        # Prefer amdgpu when a GPU is claimed by both amdgpu and radeon.
        [ "$m" = radeon ] && [ "$has_amdgpu" = 1 ] && continue
        case " $loaded " in *" $m "*) continue ;; esac
        modprobe -q "$m" >/dev/null 2>&1 || true
        loaded="$loaded $m"
    done
done
# alsa-base.conf's "install snd" runs modprobe snd-seq; have it loaded so that never fails.
modprobe -q snd-seq >/dev/null 2>&1 || true
echo "ammonite-splash: preloaded safe drivers:${loaded:- none} snd_seq" >/dev/kmsg 2>/dev/null || true
return 0 2>/dev/null || exit 0
