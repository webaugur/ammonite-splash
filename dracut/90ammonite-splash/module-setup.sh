#!/bin/bash
# dracut module: start ammonite-splash inside the initrd (systemd initrd), as early as udev.
# Included automatically when /etc/default/ammonite-splash has AMMONITE_SPLASH_INITRAMFS=yes
# (enable-ammonite-splash-initramfs.sh also lists it in /etc/dracut.conf.d/90-ammonite-splash.conf).
#
# The initrd runs the real root's own ammonite-splash.service (same unit name, IgnoreOnIsolate=yes),
# so systemd keeps it running across switch_root the way plymouth-start.service survives; an
# initrd-only drop-in renames the process @ammonite-splash so systemd's switch_root/shutdown
# killing spree skips it. The splash then chroots into the real root by itself.

_ammonite_conf() { [ -r "${dracutsysrootdir-}/etc/default/ammonite-splash" ] && . "${dracutsysrootdir-}/etc/default/ammonite-splash"; }

check() {
    require_binaries /usr/bin/ammonite-splash || return 1
    _ammonite_conf
    [ "${AMMONITE_SPLASH_INITRAMFS:-no}" = yes ] || return 255
    return 0
}

depends() {
    echo systemd drm ammonite-initramfs
    return 0
}

install() {
    _ammonite_conf
    local f theme="/usr/share/ammonite-splash/themes/${AMMONITE_SPLASH_THEME:-default}"
    inst_binary /usr/bin/ammonite-splash
    # 0.1.16 (#44): ammonite-splash.service has ExecCondition=/usr/lib/ammonite-splash/ammonite-splash-already-running.
    # Without it in the initrd, systemd cannot run the condition and skips the unit, so the initrd splash never started.
    inst_simple /usr/lib/ammonite-splash/ammonite-splash-already-running
    inst_simple /etc/default/ammonite-splash
    case ${AMMONITE_SPLASH_THEME:-default} in /*) theme=$AMMONITE_SPLASH_THEME;; esac
    # Theme (theme.json + frames.amsa + chime.wav + wait.wav): the packed animation is read once into RAM.
    if [ -d "${dracutsysrootdir-}$theme" ]; then
        while IFS= read -r f; do inst "$f"; done < <(find "${dracutsysrootdir-}$theme" \( -type f -o -type l \) | sed "s|^${dracutsysrootdir-}||")
    fi
    [ -e "${dracutsysrootdir-}/usr/share/ammonite-splash/chime.wav" ] && inst /usr/share/ammonite-splash/chime.wav
    # libasound is dlopen()ed for the chime. Ship it plus the minimal config it needs to open
    # plughw:C,D (alsa.conf, cards/, pcm/); skip ucm2 (4 MB) and alsa.conf.d (PipeWire/Pulse plugins).
    inst_libdir_file "libasound.so.2*"
    inst /usr/share/alsa/alsa.conf
    for d in cards pcm; do
        [ -d "${dracutsysrootdir-}/usr/share/alsa/$d" ] || continue
        while IFS= read -r f; do inst "$f"; done < <(find "${dracutsysrootdir-}/usr/share/alsa/$d" -type f | sed "s|^${dracutsysrootdir-}||")
    done
    # The real root's own unit, plus an initrd-only drop-in.
    inst_simple "$systemdsystemunitdir/ammonite-splash.service"
    mkdir -p "$initdir$systemdsystemunitdir/ammonite-splash.service.d" "$initdir$systemdsystemunitdir/sysinit.target.wants"
    printf '[Service]\nEnvironment=AMMONITE_SPLASH_INITRD=1\n' > "$initdir$systemdsystemunitdir/ammonite-splash.service.d/initrd.conf"
    ln -sf ../ammonite-splash.service "$initdir$systemdsystemunitdir/sysinit.target.wants/ammonite-splash.service"
    # #40: early display, audio and USB/HID drivers belong to ammonite-initramfs.
}
