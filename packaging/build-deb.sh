#!/bin/bash
# Build packaging/out/ammonite-splash_<ver>-<rev>_<arch>.deb.  Run via: run-build -- packaging/build-deb.sh
set -euo pipefail
umask 022
cd "$(dirname "$0")/.."
PKG=ammonite-splash
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
REV=${REV:-1}
ARCH=$(dpkg --print-architecture)
OUTDIR=packaging/out
ROOT=packaging/stage/$PKG
DEB=$OUTDIR/${PKG}_${VERSION}-${REV}_${ARCH}.deb

cargo build --release --locked
theme=themes/default
[ -f "$theme/theme.json" ] || { echo "missing $theme/theme.json" >&2; exit 1; }
./target/release/ammonite-splash theme-check "$PWD/$theme"
./target/release/ammonite-splash wav-info "$theme/chime.wav"
[ ! -f "$theme/wait.wav" ] || ./target/release/ammonite-splash wav-info "$theme/wait.wav"
./target/release/ammonite-splash wav-info "$theme/crt-off.wav"

rm -rf "$ROOT"; mkdir -p "$ROOT/DEBIAN" "$OUTDIR"
install -Dm0755 target/release/ammonite-splash "$ROOT/usr/bin/ammonite-splash"
ln -s ammonite-splash "$ROOT/usr/bin/ammonite-splash-ctl"
install -Dm0755 scripts/import-video-theme.sh "$ROOT/usr/bin/ammonite-splash-import-video"
mkdir -p "$ROOT/usr/share/ammonite-splash/themes"
cp -r "$theme" "$ROOT/usr/share/ammonite-splash/themes/default"
# frames/ holds the wizard on black (source for composite-wallpaper.py); the shipped animation is frames-landscape/.
rm -rf "$ROOT/usr/share/ammonite-splash/themes/default/frames"
# CRT power-off assets live outside the theme so they stay out of the initrd (the dracut module copies the whole theme).
install -Dm0644 "$theme/crt-off.wav" "$ROOT/usr/share/ammonite-splash/shutdown/crt-off.wav"
install -Dm0644 "$theme/shutdown-desktop.png" "$ROOT/usr/share/ammonite-splash/shutdown/shutdown-desktop.png"
rm -f "$ROOT/usr/share/ammonite-splash/themes/default/crt-off.wav" "$ROOT/usr/share/ammonite-splash/themes/default/shutdown-desktop.png"
# Ship the wizard as one packed .amsa file (one sequential read at boot) instead of 120 PNGs.
# Visually-lossless denoise for this video-sourced cartoon: max error 16/255 per channel.
# shellcheck disable=SC2086
./target/release/ammonite-splash pack "$ROOT/usr/share/ammonite-splash/themes/default" --strip ${PACK_OPTS:---threshold 16 --quantize 4 --keep-dark --keyint 100}
./target/release/ammonite-splash theme-check "$PWD/$ROOT/usr/share/ammonite-splash/themes/default"
find "$ROOT/usr/share/ammonite-splash" -type f -exec chmod 0644 {} +
# System-wide fallback chime (used when a theme ships none): points at the default theme's chime.
ln -s themes/default/chime.wav "$ROOT/usr/share/ammonite-splash/chime.wav"
for u in systemd/*.service; do install -Dm0644 "$u" "$ROOT/usr/lib/systemd/system/$(basename "$u")"; done
# 0.1.13: session CRT helper, run in the user's Wayland session from login; plays the CRT collapse on the
# live desktop at logind PrepareForShutdown, before the compositor exits.
install -Dm0755 session/ammonite-splash-crt-session "$ROOT/usr/lib/ammonite-splash/ammonite-splash-crt-session"
# webaugur/ammonite#44: ExecCondition helper (formerly injected by the Live ISO build).
install -Dm0755 systemd/ammonite-splash-already-running "$ROOT/usr/lib/ammonite-splash/ammonite-splash-already-running"
install -Dm0644 systemd/user/ammonite-splash-crt-session.service "$ROOT/usr/lib/systemd/user/ammonite-splash-crt-session.service"
install -d "$ROOT/usr/lib/systemd/user/graphical-session.target.wants"
ln -sf ../ammonite-splash-crt-session.service "$ROOT/usr/lib/systemd/user/graphical-session.target.wants/ammonite-splash-crt-session.service"
install -Dm0644 tmpfiles/ammonite-splash-crt.conf "$ROOT/usr/lib/tmpfiles.d/ammonite-splash-crt.conf"
install -Dm0755 dracut/90ammonite-splash/module-setup.sh "$ROOT/usr/lib/dracut/modules.d/90ammonite-splash/module-setup.sh"
install -Dm0644 packaging/default/ammonite-splash "$ROOT/etc/default/ammonite-splash"
install -Dm0644 README.md "$ROOT/usr/share/doc/$PKG/README.md"
install -Dm0644 packaging/copyright "$ROOT/usr/share/doc/$PKG/copyright"
printf '%s (%s-%s) resolute; urgency=medium\n\n  * 0.1.18 (webaugur/ammonite#15): continue wait music on every hardware PipeWire output once the sinks exist, adding late sinks. Run frame prefetch at normal priority, prebuffer the intro and show slightly late frames instead of freezing. Save the splash frame for the desktop crossfade. Mirror rebuilt initrds for ZFSBootMenu.\n\n -- David L Norris <dave@webaugur.com>  %s\n\nammonite-splash (0.1.17-1) resolute; urgency=medium\n\n  * 0.1.17 (webaugur/ammonite#41, #40, #15): retire the initramfs-tools hook and init-top script; all early driver preloading is owned by ammonite-initramfs. Hide the VT cursor when the splash takes the console and at shutdown. Keep animation and wait music running until the desktop appears. Skip the remaining audio settle time when early preload already settled the sound cards. Order the handoff and shutdown explicitly against the Live ISO autologin. The shutdown quiet service no longer waits on systemctl, which timed out on the 2026-12-25 shutdown. Mark the session CRT animation done only after it completes, and start its clock when the window is mapped.\n\n -- David L Norris <dave@webaugur.com>  %s\n\nammonite-splash (0.1.16-1) resolute; urgency=medium\n\n  * 0.1.16 (webaugur/ammonite#44): the dracut module 90ammonite-splash now puts /usr/lib/ammonite-splash/ammonite-splash-already-running in the initrd. Since 0.1.14-1 ammonite-splash.service runs it as ExecCondition, but the dracut module never copied it, so in the initrd systemd failed the condition (Unable to locate executable) and skipped ammonite-splash.service; the splash only started from the real root after switch_root (Tower5810 boot of 2026-12-25 16:35 EST, and the 2026-12-25 16:12 Live ISO initrd, which lacks the helper).\n\n -- David L Norris <dave@webaugur.com>  %s\n\nammonite-splash (0.1.15-1) resolute; urgency=medium\n\n  * 0.1.15 (webaugur/ammonite#41, webaugur/ammonite#44): the dracut pre-udev hook preload-safe-drivers.sh no longer calls a bare exit 0. dracut sources pre-udev hooks, so the exit ended dracut-pre-udev itself and the rest of that stage was skipped. Its three exits (AMMONITE_SPLASH_PRELOAD disabled, modprobe missing, and the end of the script) are now return 0 2>/dev/null || exit 0, which returns when the script is sourced by dracut and exits when it is executed by the initramfs-tools init-top script.\n\n -- David L Norris <dave@webaugur.com>  %s\n\nammonite-splash (0.1.14-1) resolute; urgency=medium\n\n  * 0.1.14 (webaugur/ammonite#44): behavior the Live ISO build used to patch in by hand now ships in the package: ammonite-splash.service ExecCondition runs /usr/lib/ammonite-splash/ammonite-splash-already-running (waits up to 1 s for a running splash to answer ctl ping); postinst masks the 9 Plymouth units (start, quit, quit-wait, read-write, switch-root, poweroff, reboot, halt, kexec) unless already masked; the initramfs-tools init-top script does not start the splash on casper live media (boot=casper), so the Live ISO splash plays once, from the root systemd. ammonite-splash --shutdown already finds /usr/share/ammonite-splash/shutdown/shutdown-desktop.png by itself, so the Live ISO ExecStart rewrite was redundant.\n\n -- David L Norris <dave@webaugur.com>  %s\n\nammonite-splash (0.1.13-1) resolute; urgency=medium\n\n  * 0.1.13: ping-pong wait loop no longer stalls on the backward pass: decoded checkpoints every 6 frames (deflated) let a backward seek restart nearby instead of re-applying up to 100 deltas from the key frame. Shutdown CRT plays inside the Wayland session: ammonite-splash-crt-session (user service, graphical-session.target) holds a logind delay inhibitor, and at PrepareForShutdown it collapses the live screen to black in a fullscreen window before the compositor exits; the late ammonite-splash-shutdown.service then keeps black instead of replaying the collapse in text mode.\n\n -- David L Norris <dave@webaugur.com>  %s\n\nammonite-splash (0.1.12-1) resolute; urgency=medium\n\n  * 0.1.12: boot wait animation replaced with the clean wait from Imogene boot-to-desktop simulation v3 (boot-to-desktop-simulation-v3.mp4): after the unchanged 120-frame intro, frames 121-494 play the v3 warm-gold wand glow with rising/orbiting sparkles (fading in over frames 121-138). The 356-frame wait (frames 139-494) ping-pongs (loop_from 138, loop_pingpong true) because the v3 sparkles are not periodic, so there is no jump or doubled sparkle at the loop point. Replaces the synthesized 0.1.8 sparkle tail (198 frames, 48-frame loop).\n\n -- David L Norris <dave@webaugur.com>  %s\n\nammonite-splash (0.1.11-1) resolute; urgency=medium\n\n  * 0.1.11 (#39): snd-seq and snd-seq-device are now in the initrd sound list, so alsa-base.conf\'\''s "install snd" no longer fails with retcode 1 in the initrd. A dracut pre-udev hook (and the initramfs-tools init-top script) preloads safe built-in display, audio and USB-HID drivers for the hardware present, matched against an allowlist, before ammonite-splash starts; storage/RAID/HBA/ZFS drivers (mpt3sas, mpt2sas, megaraid_sas, ahci, nvme, zfs, spl, md_*, dm_*, scsi_*) are never touched. AMMONITE_SPLASH_PRELOAD=no disables the preload; AMMONITE_SPLASH_PRELOAD_EXTRA adds modules.\n\n -- David L Norris <dave@webaugur.com>  %s\n\nammonite-splash (0.1.10-1) resolute; urgency=medium\n\n  * 0.1.10: postinst rebuilds the initrd (dracut --force, or update-initramfs -u) and the UKI (/usr/local/sbin/ammonite-uki --build-only --quiet) on configure when AMMONITE_SPLASH_INITRAMFS=yes on a running system (skipped in chroots), so upgrading ammonite-splash needs no manual rebuild; rebuild failures only warn.\n\n -- David L Norris <dave@webaugur.com>  %s\n\nammonite-splash (0.1.9-1) resolute; urgency=medium\n\n  * 0.1.9: CRT power-off at shutdown and reboot (ammonite-splash --shutdown, ammonite-splash-shutdown.service): vertical deflection collapse to a blazing white-cyan beam (0.24 s), horizontal collapse to a dot (0.16 s), phosphor afterglow to black (0.18 s) at 60 fps, with crt-off.wav in sync on every sound card (relay click, falling flyback whine, HV static crackle, transformer thunk as the dot goes out).\n  * After the thunk the display is powered off (connector DPMS Off, else CRTC off) and an @ammonite-splash holder keeps DRM master until power-off, so the fbdev console cannot repaint or wake the screen; console text is silenced (printk console level 0, systemd status off, KD_GRAPHICS on the foreground VT), so no systemd, dracut or kernel shutdown text appears. Nothing persists across reboot.\n\n -- David L Norris <dave@webaugur.com>  %s\n\nammonite-splash (0.1.8-1) resolute; urgency=medium\n\n  * 0.1.8: the wizard no longer freezes on its last frame: theme.json loop_from (plus optional loop_pingpong) loops a 2 s sparkle tail (twinkling stars over the wand crescent, wand tip and the Cherokee name) until the splash is told to stop; the packer puts a keyframe at loop_from and the renderer keeps the loop frames in RAM (cache up to 256 MiB), so looping costs almost no CPU. The Wild Potato Clan dark wallpaper is embedded behind the animation.\n  * The wait music now crossfades in under the gong tail (starts 3.5 s before the gong ends, 2 s sin^2 fade-in on the same stream) instead of after a 0.9 s pause.\n\n -- David L Norris <dave@webaugur.com>  %s\n\nammonite-splash (0.1.7-1) resolute; urgency=medium\n\n  * 0.1.7: wait music: after the gong a seamless 16 s dystopian ticking loop (themes/default/wait.wav, theme.json wait_chime, --wait-chime / --no-wait-chime / AMMONITE_SPLASH_WAIT_CHIME) plays on the same open sound devices until the compositor paints, so you can hear the machine is alive while the desktop is still loading. It stops within one 43 ms write (snd_pcm_drop), closes the cards at once, and ends early when PipeWire starts so WirePlumber can open them (--wait-keep-pipewire overrides).\n  * Mixer restore no longer clobbers the system: a control is put back only if it still holds the value we set and alsa-restore.service has not run since; volumes and switches the desktop set while we held the card are left alone.\n\n -- David L Norris <dave@webaugur.com>  %s\n\nammonite-splash (0.1.6-1) resolute; urgency=medium\n\n  * 0.1.6: chime ALSA buffer 500 ms (falling back to 250/200/100 ms), 2048-frame writes, underrun count logged per device; frame prefetch threads niced to 10 and chime writers try nice -5, so the gong does not stutter during busy initrd I/O.\n\n -- David L Norris <dave@webaugur.com>  %s\n\nammonite-splash (0.1.5-1) resolute; urgency=medium\n\n  * 0.1.5: while the chime plays, output playback volumes below max (Master, Headphone, Speaker+LO, PCM, Line Out, HDMI IEC958 ...) are raised to max as well as unmuting muted output switches; every original volume and switch is restored afterwards. Input, mic, boost, capture and loopback controls are never touched.

 -- David L Norris <dave@webaugur.com>  %s

ammonite-splash (0.1.4-1) resolute; urgency=medium

  * 0.1.4: chime plays on all outputs at once (analog, USB, connected HDMI) after a 1.5 s settle window, so it is heard wherever the speakers are; devices are opened one after another, then written in parallel; per-card temporary unmute restored afterwards. --chime-device / AMMONITE_SPLASH_CHIME_DEVICE pins one device.\n\n -- David L Norris <dave@webaugur.com>  %s\n\nammonite-splash (0.1.3-1) resolute; urgency=medium\n\n  * 0.1.3: plays once: the initrd runs the real root unit (same name, IgnoreOnIsolate=yes, @argv0) so it survives switch_root, then chroots into the real root to keep /dev, /run and libasound.\n  * Hot-swap also while holding the last frame: 250 ms health poll notices a removed card or a real GPU replacing simpledrm.\n  * quit keeps the last frame on the CRTC until the compositor paints (up to 60 s) instead of exiting after 5 s.\n  * Chime: scans /dev/snd playback PCMs (analog/USB before HDMI, default last), retries for 25 s; common sound drivers in the initrd.\n\n -- David L Norris <dave@webaugur.com>  %s\n\nammonite-splash (0.1.2-1) resolute; urgency=medium\n\n  * 0.1.2: wizard theme ships as one packed frames.amsa (delta + left-predicted literals + deflate, one sequential read, no per-frame PNG decode); pack and bench subcommands.\n  * DRM hot-swap: when the card vanishes (simpledrm replaced by amdgpu) reopen the new /dev/dri/card* and keep animating; skip the quit wait on a dead display; simpledrm presents only on frame change.\n  * No duplicate main-thread frame decode after the prefetch timeout: keep the last frame up instead.\n  * dracut module (90ammonite-splash) alongside the initramfs-tools hook.\n\n -- David L Norris <dave@webaugur.com>  %s\n\nammonite-splash (0.1.1-1) resolute; urgency=medium\n\n  * 0.1.1: temporarily unmute muted ALSA output switches while the boot chime plays, then restore them.\n\n -- David L Norris <dave@webaugur.com>  %s\n\nammonite-splash (0.1.0-1) resolute; urgency=medium\n\n  * Initial release: Rust DRM/KMS splash, socket handoff, ALSA chime, Ammonite wizard theme.\n\n -- David L Norris <dave@webaugur.com>  %s\n' \
  "$PKG" "$VERSION" "$REV" "$(date -R)" "$(date -R)" "$(date -R)" "$(date -R)" "$(date -R)" "$(date -R)" "$(date -R)" "$(date -R)" "$(date -R)" "$(date -R)" "$(date -R)" "$(date -R)" "$(date -R)" "$(date -R)" "$(date -R)" "$(date -R)" "$(date -R)" "$(date -R)" "$(date -R)" | gzip -9n > "$ROOT/usr/share/doc/$PKG/changelog.Debian.gz"

find "$ROOT" -type d -exec chmod 0755 {} +
chmod 0644 "$ROOT/usr/share/doc/$PKG/changelog.Debian.gz"
tmp=$(mktemp -d); mkdir -p "$tmp/debian"; echo "Source: $PKG" > "$tmp/debian/control"
SHLIBS=$(cd "$tmp" && dpkg-shlibdeps -O -e"$OLDPWD/$ROOT/usr/bin/$PKG" 2>/dev/null | sed 's/^shlibs:Depends=//')
rm -rf "$tmp"
SIZE=$(du -sk --apparent-size "$ROOT" | cut -f1)
cat > "$ROOT/DEBIAN/control" <<EOF
Package: $PKG
Version: $VERSION-$REV
Architecture: $ARCH
Maintainer: David L Norris <dave@webaugur.com>
Installed-Size: $SIZE
Depends: ${SHLIBS:-libc6}, ammonite-initramfs (>= 0.2.0-1), dracut-core | dracut
Recommends: libasound2t64 | libasound2, python3-gi, gir1.2-gtk-4.0, pipewire-bin
Suggests: ffmpeg
Section: misc
Priority: optional
Homepage: https://github.com/webaugur/ammonite
Description: lean zero-flicker boot splash (Plymouth replacement) for Ammonite
 ammonite-splash draws an animated frame-sequence theme straight to DRM/KMS
 (fbdev fallback), plays a startup chime through ALSA the moment a sound card
 appears, and hands the screen to the display manager without a black flash by
 dropping DRM master over /run/ammonite-splash.sock.
 .
 Installed side by side with Plymouth: nothing is enabled until you run
 systemctl enable (see /usr/share/doc/ammonite-splash/README.md).
EOF
echo /etc/default/ammonite-splash > "$ROOT/DEBIAN/conffiles"
cat > "$ROOT/DEBIAN/postinst" <<'EOF'
#!/bin/sh
set -e
if [ "$1" = configure ]; then
	if [ -d /run/systemd/system ]; then systemctl daemon-reload || true; fi
	# webaugur/ammonite#44: mask Plymouth (ammonite-splash replaces it). Done here rather than as
	# packaged symlinks because existing Ammonite systems already carry these masks as unowned
	# /dev/null symlinks, which dpkg would refuse to overwrite. Only masks a unit that is not
	# masked yet; an existing mask (owned or not) is left alone.
	for u in plymouth-start.service plymouth-quit.service plymouth-quit-wait.service plymouth-read-write.service \
	         plymouth-switch-root.service plymouth-poweroff.service plymouth-reboot.service plymouth-halt.service \
	         plymouth-kexec.service; do
		if [ ! -e "/etc/systemd/system/$u" ] && [ ! -L "/etc/systemd/system/$u" ]; then
			ln -s /dev/null "/etc/systemd/system/$u" || true
		fi
	done
	# Rebuild the initrd and UKI when the initramfs splash is enabled, so an
	# upgrade needs no manual rebuild. Only on a running system, never in a chroot.
	AMMONITE_SPLASH_INITRAMFS=no
	if [ -r /etc/default/ammonite-splash ]; then
		. /etc/default/ammonite-splash || true
	fi
	if [ "$AMMONITE_SPLASH_INITRAMFS" = yes ] && [ -d /run/systemd/system ] && ! ischroot 2>/dev/null; then
		if command -v dracut >/dev/null 2>&1 && [ -d /usr/lib/dracut/modules.d/90ammonite-splash ]; then
			dracut --force || echo "ammonite-splash: dracut --force failed; initrd not rebuilt" >&2
			if [ -x /usr/sbin/ammonite-zboot-sync ]; then
				/usr/sbin/ammonite-zboot-sync --quiet || echo "ammonite-splash: ZFSBootMenu sync failed; run: sudo ammonite-zboot-sync" >&2
			fi
		fi
		if [ -x /usr/local/sbin/ammonite-uki ]; then
			/usr/local/sbin/ammonite-uki --build-only --quiet || echo "ammonite-splash: UKI rebuild failed; run: sudo /usr/local/sbin/ammonite-uki --build-only" >&2
		fi
	fi
fi
exit 0
EOF
cat > "$ROOT/DEBIAN/prerm" <<'EOF'
#!/bin/sh
set -e
if [ "$1" = remove ] && [ -d /run/systemd/system ]; then
  systemctl disable ammonite-splash.service ammonite-splash-deactivate.service ammonite-splash-quit.service ammonite-splash-shutdown.service ammonite-splash-shutdown-quiet.service >/dev/null 2>&1 || true
fi
exit 0
EOF
cat > "$ROOT/DEBIAN/postrm" <<'EOF'
#!/bin/sh
set -e
if [ -d /run/systemd/system ]; then systemctl daemon-reload || true; fi
exit 0
EOF
chmod 0755 "$ROOT/DEBIAN/postinst" "$ROOT/DEBIAN/prerm" "$ROOT/DEBIAN/postrm"
dpkg-deb --root-owner-group -Zxz --build "$ROOT" "$DEB" >/dev/null
echo "$DEB"
