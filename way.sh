#!/bin/bash
# A stock Ubuntu desktop (RELEASE: noble, resolute) in a virtual PC that has a USB keyboard and a USB tablet of its own.
set -uo pipefail
[ "${CI:-}" = true ] || exit 2
here=$PWD; out=$here/way; mkdir -p "$out"; vm=/mnt/vm; sudo mkdir -p $vm; sudo chown "$USER" $vm; cd $vm || exit 1
say() { echo "##### $(date +%T) $*"; }
export PC=1440x900 SCALE=1
ssh-keygen -q -t ed25519 -N "" -f key
cat > user-data <<U
#cloud-config
users:
  - name: demo
    sudo: ALL=(ALL) NOPASSWD:ALL
    shell: /bin/bash
    lock_passwd: false
    plain_text_passwd: demo
    ssh_authorized_keys: ["$(cat key.pub)"]
U
printf 'instance-id: way\nlocal-hostname: pc\n' > meta-data
cloud-localds seed.img user-data meta-data
say image; curl -sSfLo base.img https://cloud-images.ubuntu.com/$RELEASE/current/$RELEASE-server-cloudimg-amd64.img || exit 1
qemu-img create -q -f qcow2 -b base.img -F qcow2 disk.img 40G
start() {
  qemu-system-x86_64 -enable-kvm -machine q35 -cpu host -smp "$(nproc)" -m 12G \
    -drive file=disk.img,if=virtio,cache=unsafe -drive file=seed.img,if=virtio,format=raw \
    -netdev user,id=n,hostfwd=tcp:127.0.0.1:2222-:22 -device virtio-net,netdev=n \
    -device virtio-vga,xres=${PC%x*},yres=${PC#*x} -device qemu-xhci -device usb-kbd -device usb-tablet \
    -audiodev none,id=a -device intel-hda -device hda-duplex,audiodev=a \
    -display none -serial file:"$out/serial.txt" -qmp unix:$vm/person,server,nowait -qmp unix:$vm/film,server,nowait -daemonize
}
g() { ssh -q -i key -p 2222 -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o ConnectTimeout=5 -o ServerAliveInterval=10 demo@127.0.0.1 "$@"; }
put() { scp -q -r -i key -P 2222 -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null "$@" demo@127.0.0.1:; }
up() { local i; for i in $(seq 1 90); do g true 2> /dev/null && return 0; sleep 2; done; say "the PC does not answer"; return 1; }
person() { python3 "$here/human.py" $vm/person "$@"; }
shot() { person shot "$vm/shot.png" && convert "$vm/shot.png" -quality 82 -resize '1440x900>' "$out/$1.jpg"; }
# A command in the desktop's session.
s() { g "set -a; eval \"\$(systemctl --user show-environment | grep -E '^(DISPLAY|WAYLAND_DISPLAY|XAUTHORITY|XDG_[A-Z_]*|DBUS_SESSION_BUS_ADDRESS|GNOME_[A-Z_]*|DESKTOP_SESSION|PATH)=')\"; set +a; $*"; }
desk() { local i; for i in $(seq 1 60); do s 'gdbus call --session --dest org.gnome.Shell --object-path /org/gnome/Shell --method org.freedesktop.DBus.Peer.Ping' > /dev/null 2>&1 && return 0; sleep 2; done; say "no desktop came"; return 1; }
# The way in when the network is gone: the console, with what it shows in a picture.
console() {
  person key ctrl+alt+f3; sleep 3; person type demo; person key enter; sleep 2; person type demo; person key enter; sleep 3
  local n=0 c; for c in "$@"; do n=$((n + 1)); person type "clear; $c"; person key enter; sleep 4; shot "console-$n"; done
}
start; up || { shot dead; exit 1; }
say install
cat > setup.sh <<'I'
#!/bin/bash
# In the PC, on its own, so that nothing ends it if the network goes for a moment.
exec > /dev/ttyS0 2>&1
export DEBIAN_FRONTEND=noninteractive NEEDRESTART_SUSPEND=1
cloud-init status --wait > /dev/null
systemctl disable -q --now unattended-upgrades apt-daily.timer apt-daily-upgrade.timer
apt-get update -qq
echo "SETUP network"
apt-get install -y -qq network-manager > /var/tmp/apt-1.log
echo 'network: {config: disabled}' > /etc/cloud/cloud.cfg.d/99-disable-network-config.cfg
rm -f /etc/netplan/50-cloud-init.yaml; printf 'network:\n  version: 2\n  renderer: NetworkManager\n' > /etc/netplan/01-network-manager-all.yaml; chmod 600 /etc/netplan/*.yaml
echo "SETUP desktop"
apt-get install -y -qq ubuntu-desktop-minimal gnome-calendar > /var/tmp/apt-2.log; tail -3 /var/tmp/apt-2.log
apt-get install -y -qq "linux-modules-extra-$(uname -r)" > /dev/null; apt-get remove -y -qq curl > /dev/null
printf "[daemon]\nAutomaticLoginEnable=true\nAutomaticLogin=demo\n" > /etc/gdm3/custom.conf
systemctl set-default graphical.target
apt-get purge -y -qq apport update-notifier > /dev/null
sudo -u demo mkdir -p ~demo/.local/bin
#GROUP#
sudo -u demo bash -c 'mkdir -p ~/.config; echo yes > ~/.config/gnome-initial-setup-done'
dpkg -l | grep -E " (gnome-shell|mutter-common|xdg-desktop-portal[a-z-]*|xwayland|pipewire|libgtk-4-1|libadwaita-1-0) " | awk '{print $2, $3}'; df -h / | tail -1; free -g | sed -n 2p
touch /var/tmp/installed; echo "SETUP done"; sync; reboot
I
sed -i 's/^#GROUP#/usermod -aG input demo/' setup.sh
put setup.sh; g 'sudo systemd-run --unit=setup --collect bash /home/demo/setup.sh'
# (What it writes to the console is lost if the login there starts at that moment.)
is_done() { grep -aq "SETUP done" "$out/serial.txt" || g 'test -f /var/tmp/installed' 2> /dev/null; }
for i in $(seq 1 340); do is_done && break; sleep 8; done
is_done || { say "the installation did not end"; tail -c 1500 "$out/serial.txt"; pkill qemu; exit 1; }
grep -a "SETUP" "$out/serial.txt"; grep -a -A 14 "SETUP desktop" "$out/serial.txt" | tail -14
say "the desktop starts"; sleep 25
up || { shot dead; console "ip -br a; nmcli -t device; systemctl --failed --no-pager | head" "journalctl -b -p err --no-pager | tail -25"; pkill qemu; exit 1; }
g 'test -f /var/tmp/installed && echo installed; uname -r'
g 'mkdir -p ~/Documents ~/Downloads ~/Desktop; printf "Milk\nEggs\n" > ~/Documents/Groceries.txt; echo "Lisbon in May" > ~/Documents/"Trip ideas.txt"; echo invoice > ~/Downloads/invoice-042.pdf'
s 'gsettings set org.gnome.desktop.screensaver lock-enabled false; gsettings set org.gnome.desktop.session idle-delay 0' 2> /dev/null
desk || { shot nodesk; g 'systemctl status gdm --no-pager | head -20; journalctl -b --no-pager -p warning | tail -40' | tee "$out/nodesk.txt"; pkill qemu; exit 1; }
sleep 12; shot desktop-1
s 'gsettings set org.gnome.desktop.screensaver lock-enabled false; gsettings set org.gnome.desktop.session idle-delay 0; echo "$XDG_SESSION_TYPE $XDG_CURRENT_DESKTOP $WAYLAND_DISPLAY $DISPLAY"; gsettings get org.gnome.desktop.interface toolkit-accessibility; id; ls -la /dev/input | head -12; for e in /sys/class/input/event*; do echo "$(readlink -f $e) $(cat $e/device/name)"; done'
put "$here"/{apps.py,allow.py,front.py,plan.jsonl} "$here/scripts/install.sh"
say "the installer, without curl"; g 'command -v curl wget pactl wpctl; sh install.sh 2>&1 | tail -5'
tar="$(find "$here/pkg" -name '*.tar.gz' | head -1)"; put "$tar"; g 'tar -xzf deskmage-*-linux-*.tar.gz -C ~/.local --strip-components=1; ~/.local/bin/deskmage --version; echo "$PATH"'
(python3 "$here/human.py" $vm/film record $vm/film.d 3000 &) ; sleep 1
g 'sudo loginctl unlock-sessions' 2> /dev/null
. "$here/stock.sh"
touch $vm/film.d/stop; sleep 2
say film; ls $vm/film.d | wc -l; (cd $vm/film.d && ffmpeg -loglevel error -y -framerate 4 -pattern_type glob -i '*.png' -vf scale=1080:-2 -pix_fmt yuv420p -crf 30 "$out/film.mp4"); ls -la "$out" | tail -4
