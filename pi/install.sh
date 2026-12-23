#!/bin/bash
# Nightwire for the Raspberry Pi 4: sets up everything on a fresh Raspberry Pi OS
# Lite (64-bit), or updates an earlier install.
#   sudo bash pi/install.sh        Safe to run again.
set -euo pipefail
[ "$(id -u)" = 0 ] || { echo "Run with sudo"; exit 1; }
HERE=$(cd "$(dirname "$0")" && pwd)

echo "== 1/6 packages"
apt-get update
apt-get install -y git kmod python3 meson ninja-build pkg-config gcc cargo rustc \
  libjpeg-dev libasound2-dev alsa-utils ffmpeg

echo "== 2/6 webcam library"
if [ ! -d /opt/uvc-gadget/include ] || ! command -v uvc-gadget >/dev/null; then
  rm -rf /opt/uvc-gadget
  git clone --depth 1 https://gitlab.freedesktop.org/camera/uvc-gadget.git /opt/uvc-gadget
  meson setup /opt/uvc-gadget/build /opt/uvc-gadget
  ninja -C /opt/uvc-gadget/build
  meson install -C /opt/uvc-gadget/build
  ldconfig
fi

echo "== 3/6 building"
export CARGO_TARGET_DIR=/var/cache/nightwire-build
(cd "$HERE" && cargo build --release --offline)

# Everything above can fail without harm. From here on the running version is replaced.
systemctl stop nightwire 2>/dev/null || true
install -m 755 "$CARGO_TARGET_DIR/release/nightwire-pi" /usr/local/bin/nightwire-pi

echo "== 4/6 system settings"
CFG=/boot/firmware/config.txt
# USB-C port acts as a device
grep -q '^dtoverlay=dwc2,dr_mode=peripheral' "$CFG" ||
  printf '\n[all]\n# Nightwire: USB-C port acts as a device\ndtoverlay=dwc2,dr_mode=peripheral\n' >> "$CFG"
echo libcomposite > /etc/modules-load.d/nightwire.conf
# Wi-Fi power saving adds delay
printf '[connection]\nwifi.powersave=2\n' > /etc/NetworkManager/conf.d/nightwire-wifi.conf

echo "== 5/6 Nightwire commands"
SHARE=/usr/local/share/nightwire
mkdir -p "$SHARE"
# Shown in Zoom while the PC is not sending video.
ffmpeg -nostdin -loglevel error -y -f lavfi -i color=c=0x101418:size=1280x720 -frames:v 1 \
  -pix_fmt yuvj420p "$SHARE/idle.jpg"
# For nightwire-test. Bursts of noise, because Zoom's noise removal hides a steady beep.
ffmpeg -nostdin -loglevel error -y -f lavfi -i testsrc=size=1280x720 -frames:v 1 -pix_fmt yuvj420p "$SHARE/test.jpg"
ffmpeg -nostdin -loglevel error -y -f lavfi \
  -i "anoisesrc=c=pink:r=48000:a=0.9:d=10,volume='if(lt(mod(t,1),0.5),1,0)':eval=frame" \
  -ac 1 -c:a pcm_s16le "$SHARE/pulse.wav"

# Settings from an earlier install are kept.
if [ ! -e /etc/nightwire.conf ]; then
  cat > /etc/nightwire.conf <<'EOF'
# The names shown on the computer. 14 characters at most for the mic.
MIC_NAME="Nightwire Mic"
CAM_NAME="Nightwire Cam"
EOF
fi
if [ ! -e /etc/default/nightwire ]; then
  cat > /etc/default/nightwire <<'EOF'
# Extra options for nightwire-pi, for example: BRIDGE_OPTIONS="--jitter-ms 30"
BRIDGE_OPTIONS=""
EOF
fi

# The Pi's USB audio driver has the mic name "Capture Inactive" built in. This makes a
# renamed copy of the driver and leaves the original file untouched.
cat > /usr/local/sbin/nightwire-rename-mic <<'EOF'
#!/usr/bin/env python3
"""nightwire-rename-mic NAME [KERNEL] | --undo [KERNEL]"""
import gzip, lzma, os, subprocess, sys
OLD = (b"Capture Inactive", b"Capture Active")
name = sys.argv[1]
kernel = sys.argv[2] if len(sys.argv) > 2 else os.uname().release
base = os.environ.get("NIGHTWIRE_MODULES", "/lib/modules")
root = f"{base}/{kernel}"
out = f"{root}/updates/nightwire/usb_f_uac2.ko"

def depmod():
    if base == "/lib/modules":
        subprocess.run(["depmod", kernel], check=True)

if name == "--undo":
    if os.path.exists(out):
        os.remove(out)
        depmod()
    sys.exit(0)
new = name.encode("ascii")
if not 1 <= len(new) <= 14:
    sys.exit("The mic name must be 1 to 14 plain characters")
stem = f"{root}/kernel/drivers/usb/gadget/function/usb_f_uac2.ko"
for ext, unpack in (("", bytes), (".xz", lzma.decompress), (".gz", gzip.decompress),
                    (".zst", lambda d: subprocess.run(["zstd", "-dc"], input=d, check=True, capture_output=True).stdout)):
    if os.path.exists(stem + ext):
        data = unpack(open(stem + ext, "rb").read())
        break
else:
    sys.exit(f"Driver file not found for kernel {kernel}")
# A signature would no longer match, and a wrong one is refused where a missing one is not.
magic = b"~Module signature appended~\n"
if data.endswith(magic):
    end = len(data) - len(magic)
    data = data[:end - 12 - int.from_bytes(data[end - 4:end], "big")]
for old in OLD:
    if data.count(old + b"\0") != 1:
        sys.exit(f"This driver version is different from what I expect ({old.decode()})")
    data = data.replace(old + b"\0", new.ljust(len(old) + 1, b"\0"))
if os.path.exists(out) and open(out, "rb").read() == data:
    sys.exit(0)
os.makedirs(os.path.dirname(out), exist_ok=True)
with open(out + ".tmp", "wb") as f:
    f.write(data)
os.replace(out + ".tmp", out)
depmod()
print(f"Mic renamed to {name}")
EOF

cat > /usr/local/sbin/nightwire-gadget <<'EOF'
#!/bin/bash
# nightwire-gadget mic | both | off   - choose what the Pi appears as over USB
# nightwire-gadget reset              - restart the USB controller (then pick a mode again)
set -euo pipefail
ROOT=${NIGHTWIRE_ROOT:-/sys/kernel/config/usb_gadget}
MODE=${1:-}
case "$MODE" in mic|both|off|reset) ;; *) echo "usage: nightwire-gadget mic|both|off|reset"; exit 1;; esac
MIC_NAME="Nightwire Mic"; CAM_NAME="Nightwire Cam"
[ -r /etc/nightwire.conf ] && . /etc/nightwire.conf
modprobe libcomposite

# Rename the mic for this kernel (again after each kernel update). If anything about the
# renamed driver fails, go back to the original: a dull name beats no mic.
if [ "$MODE" != off ] && [ "$MODE" != reset ] && ! lsmod | grep '^usb_f_uac2 ' >/dev/null; then
  nightwire-rename-mic "$MIC_NAME" || echo "Could not rename the mic; carrying on with the default name."
  modprobe usb_f_uac2 || { echo "Renamed driver would not load; using the original."; nightwire-rename-mic --undo; modprobe usb_f_uac2; }
fi

# Already in this mode: leave it alone. Reconnecting while plugged in can leave the port dead.
if [ "$MODE" != off ] && [ "$MODE" != reset ] && [ -s "$ROOT/nightwire_$MODE/UDC" ] && [ -n "$(tr -d '[:space:]' < "$ROOT/nightwire_$MODE/UDC")" ]; then
  echo "USB mode: $MODE (already on)"; exit 0
fi

# Only one personality can own the USB port, so release it first.
for u in "$ROOT"/nightwire_*/UDC; do
  [ -e "$u" ] && { echo "" > "$u"; } 2>/dev/null || true
done
[ "$MODE" = off ] && exit 0
if [ "$MODE" = reset ]; then
  # The driver can stay asleep after a disconnect. Unloading it from the port and back wakes it.
  DRV=${NIGHTWIRE_DRV:-/sys/bus/platform/drivers/dwc2}
  for d in "$DRV"/*.usb; do
    [ -e "$d" ] || continue
    d=${d##*/}
    echo "$d" > "$DRV/unbind"; sleep 1; echo "$d" > "$DRV/bind"
  done
  sleep 1
  echo "USB controller restarted"
  exit 0
fi

UDC=$(ls /sys/class/udc 2>/dev/null | head -n1 || true)
[ -n "$UDC" ] || { echo "No USB device controller. Reboot after setup, then try again."; exit 1; }

G=$ROOT/nightwire_$MODE
if [ ! -d "$G" ]; then
  mkdir "$G"
  echo 0x1d6b > "$G/idVendor"          # Linux Foundation
  echo 0x0104 > "$G/idProduct"         # multifunction composite gadget
  echo 0x0200 > "$G/bcdUSB"
  echo 0xEF > "$G/bDeviceClass"
  echo 0x02 > "$G/bDeviceSubClass"
  echo 0x01 > "$G/bDeviceProtocol"
  if [ "$MODE" = mic ]; then echo 0x0301 > "$G/bcdDevice"; else echo 0x0302 > "$G/bcdDevice"; fi
  mkdir -p "$G/strings/0x409" "$G/configs/c.1/strings/0x409"
  if [ "$MODE" = mic ]; then PRODUCT=$MIC_NAME; else PRODUCT=$CAM_NAME; fi
  echo "nightwire-$MODE" > "$G/strings/0x409/serialnumber"
  echo "Nightwire"      > "$G/strings/0x409/manufacturer"
  echo "$PRODUCT"      > "$G/strings/0x409/product"
  echo "Nightwire"      > "$G/configs/c.1/strings/0x409/configuration"
  echo 500 > "$G/configs/c.1/MaxPower"

  if [ "$MODE" = both ]; then
    F=$G/functions/uvc.0
    mkdir -p "$F"
    { printf %s "$CAM_NAME" > "$F/function_name"; } 2>/dev/null || true
    FR=$F/streaming/mjpeg/m/720p
    mkdir -p "$FR"
    echo 1280 > "$FR/wWidth"
    echo 720  > "$FR/wHeight"
    echo $((1280 * 720 * 2)) > "$FR/dwMaxVideoFrameBufferSize"
    echo 333333 > "$FR/dwDefaultFrameInterval"
    echo 333333 > "$FR/dwFrameInterval"   # 30 fps, in 100 ns units
    mkdir "$F/streaming/header/h"
    ln -s "$F/streaming/mjpeg/m" "$F/streaming/header/h/m"
    for s in fs hs ss; do ln -s "$F/streaming/header/h" "$F/streaming/class/$s/h"; done
    mkdir "$F/control/header/h"
    for s in fs ss; do ln -s "$F/control/header/h" "$F/control/class/$s/h"; done
    echo 2048 > "$F/streaming_maxpacket"  # most the Pi 4 USB buffers can hold
    ln -s "$F" "$G/configs/c.1/uvc.0"
  fi

  # "p_" = Pi to computer, i.e. a microphone. c_chmask 0 = no speaker.
  A=$G/functions/uac2.0
  mkdir -p "$A"
  echo 0 > "$A/c_chmask"
  echo 1 > "$A/p_chmask"
  echo 48000 > "$A/p_srate"
  echo 2 > "$A/p_ssize"
  { echo "$MIC_NAME" > "$A/function_name"; echo "$MIC_NAME" > "$A/if_ctrl_name"; } 2>/dev/null || true
  ln -s "$A" "$G/configs/c.1/uac2.0"
fi
echo "$UDC" > "$G/UDC"
echo "USB mode: $MODE"
EOF

cat > /usr/local/sbin/nightwire-test <<'EOF'
#!/bin/bash
# nightwire-test mic | both   - pulsing test sound, plus a test picture in "both". Ctrl+C stops.
MODE=${1:-both}
[ "$(id -u)" = 0 ] || { echo "Run with sudo"; exit 1; }
systemctl stop nightwire 2>/dev/null && echo "Bridge paused. Afterwards run: sudo systemctl start nightwire"
SHARE=/usr/local/share/nightwire
VIDEO= SOUND=
start() {
  nightwire-gadget "$MODE" || return 1
  if [ "$MODE" = both ]; then uvc-gadget -i "$SHARE/test.jpg" uvc.0 >/tmp/nightwire-video.log 2>&1 & VIDEO=$!; fi
  # Sound only flows while an app on the computer is listening, so keep retrying.
  ( while :; do aplay -q -D plughw:UAC2Gadget "$SHARE/pulse.wav" >/dev/null 2>&1; sleep 0.3; done ) & SOUND=$!
}
halt() {
  [ -n "$SOUND" ] && kill "$SOUND" 2>/dev/null
  pkill -x aplay 2>/dev/null
  [ -n "$VIDEO" ] && kill "$VIDEO" 2>/dev/null
  wait 2>/dev/null
  SOUND= VIDEO=
}
trap 'halt; exit 0' INT TERM
UDC=$(ls /sys/class/udc 2>/dev/null | head -n1)
state() { cat "/sys/class/udc/$UDC/state" 2>/dev/null; }
hw() { awk '/^hw_ptr/{print $3}' /proc/asound/UAC2Gadget/pcm0p/sub0/status 2>/dev/null; }
[ -r /etc/nightwire.conf ] && . /etc/nightwire.conf
# Left over from an earlier run: begin with a fresh USB connection.
if grep -qs . /sys/kernel/config/usb_gadget/nightwire_*/UDC; then nightwire-gadget reset; fi
start || exit 1
echo "Running. On the Mac, look for '${MIC_NAME:-}' and '${CAM_NAME:-}'. Ctrl+C stops."
LAST= DOWN=0 RESETS=0
while :; do
  a=$(hw); sleep 2; b=$(hw)
  if [ "$(state)" != configured ]; then
    DOWN=$((DOWN + 1)); NOW="USB: waiting for the computer to connect..."
    if [ "$DOWN" -ge 6 ]; then
      if [ "$RESETS" -lt 2 ]; then
        RESETS=$((RESETS + 1)); DOWN=0
        echo "USB: still not connected. Restarting the USB port (try $RESETS of 2)..."
        halt; nightwire-gadget reset; start || exit 1
      else
        NOW="USB: could not connect. Unplug the USB-C cable from the Mac for 5 seconds and plug it back in (this restarts the Pi)."
      fi
    fi
  else
    DOWN=0
    if [ -n "$b" ] && [ "$a" != "$b" ]; then NOW="Mic: the computer is receiving sound"
    else NOW="USB: connected. No app is listening to the mic yet"; fi
  fi
  [ "$NOW" = "$LAST" ] || echo "$NOW"
  LAST=$NOW
done
EOF

cat > /usr/local/sbin/nightwire-start <<'EOF'
#!/bin/bash
set -e
# sudo is slow and complains if the Pi can't find its own name.
grep -qw "$(hostname)" /etc/hosts || printf '127.0.1.1\t%s\n' "$(hostname)" >> /etc/hosts || true
# After a restart the USB port needs waking up; on a fresh boot this is skipped.
if grep -qs . /sys/kernel/config/usb_gadget/nightwire_*/UDC; then nightwire-gadget reset; fi
nightwire-gadget both
# shellcheck disable=SC2086
exec /usr/local/bin/nightwire-pi --idle /usr/local/share/nightwire/idle.jpg ${BRIDGE_OPTIONS:-}
EOF

cat > /usr/local/bin/nightwire-status <<'EOF'
#!/bin/bash
# Live view of what the bridge is doing. Ctrl+C leaves; the bridge keeps running.
exec sudo journalctl -u nightwire -n 15 -f -o cat
EOF
chmod 755 /usr/local/sbin/nightwire-{rename-mic,gadget,test,start} /usr/local/bin/nightwire-status

cat > /etc/systemd/system/nightwire.service <<'EOF'
[Unit]
Description=Nightwire USB microphone and webcam bridge
After=systemd-modules-load.service sys-kernel-config.mount
StartLimitIntervalSec=0

[Service]
EnvironmentFile=-/etc/default/nightwire
ExecStart=/usr/local/sbin/nightwire-start
Restart=always
RestartSec=2

[Install]
WantedBy=multi-user.target
EOF

echo "== 6/6 starting at power-on"
( . /etc/nightwire.conf; nightwire-rename-mic "$MIC_NAME" ) || echo "Mic rename skipped; everything else is fine."
depmod || true
systemctl daemon-reload
systemctl enable nightwire

echo
echo "Done. Now run: sudo reboot"
echo "After that, connect with: ssh ${SUDO_USER:-YOURNAME}@$(hostname).local"
