#!/system/bin/sh
# Prepare the NUC Device for an offline run against the local server. Run as root, BEFORE launching
# the game, and again after every MuMu restart (none of this survives a reboot). Safe to run twice.
#
#   sh nuc_setup.sh <ca file name in this folder> <local port> <game uid>
#
# Host names come from hosts.txt next to this script.
#
# 1. Network block for the game (its uid, read from the device by nuc_device.py): everything dropped except loopback.
# 2. The game's TCP to 127.0.0.1:443 is redirected to 127.0.0.1:<local port>, where adb reverse
#    hands it to the PC (adbd runs as shell and cannot listen on 443 itself).
# 3. /system/etc/hosts is replaced (bind mount) so the names in hosts.txt resolve to 127.0.0.1.
# 4. Our CA is added to the system CA store (APEX conscrypt, Android 14+), as Woofia did.
set -e
HERE=$(cd "$(dirname "$0")" && pwd)
CA=$1
PORT=$2
UID_GAME=$3
HOSTS_NAMES=$(grep -v "^#" $HERE/hosts.txt | tr -d "\r")
[ -n "$CA" ] && [ -n "$PORT" ] && [ -n "$UID_GAME" ] || { echo "usage: nuc_setup.sh <ca.0> <port> <game uid>"; exit 1; }

# Run each mount in init's namespace, in both zygotes and in their children.
everywhere() {
  nsenter --mount=/proc/1/ns/mnt -- "$@"
  for Z in $(pidof zygote) $(pidof zygote64); do
    nsenter --mount=/proc/$Z/ns/mnt -- "$@" 2>/dev/null || true
    for P in $(ps -o PID= -P $Z); do
      nsenter --mount=/proc/$P/ns/mnt -- "$@" 2>/dev/null || true
    done
  done
}

# 1. Block. Remove our old rules, then from the top: loopback ACCEPT, TCP REJECT with a reset (a blocked
#    connection fails at once instead of hanging, which stalls web pages), DROP for everything else.
for T in iptables ip6tables; do
  while $T -D OUTPUT -m owner --uid-owner $UID_GAME -j DROP 2>/dev/null; do :; done
  while $T -D OUTPUT -p tcp -m owner --uid-owner $UID_GAME -j REJECT --reject-with tcp-reset 2>/dev/null; do :; done
  while $T -D OUTPUT -o lo -m owner --uid-owner $UID_GAME -j ACCEPT 2>/dev/null; do :; done
  $T -I OUTPUT -m owner --uid-owner $UID_GAME -j DROP
  $T -I OUTPUT -p tcp -m owner --uid-owner $UID_GAME -j REJECT --reject-with tcp-reset
  $T -I OUTPUT -o lo -m owner --uid-owner $UID_GAME -j ACCEPT
done

# 2. Port 443 on loopback -> local port.
while iptables -t nat -D OUTPUT -p tcp -d 127.0.0.1 --dport 443 -m owner --uid-owner $UID_GAME \
      -j REDIRECT --to-ports $PORT 2>/dev/null; do :; done
iptables -t nat -I OUTPUT -p tcp -d 127.0.0.1 --dport 443 -m owner --uid-owner $UID_GAME \
  -j REDIRECT --to-ports $PORT

# 3. hosts.
H=$HERE/hosts
{
  echo "127.0.0.1       localhost"
  echo "::1             ip6-localhost"
  for N in $HOSTS_NAMES; do echo "127.0.0.1       $N"; done
} > $H
chown root:root $H; chmod 644 $H; chcon u:object_r:system_file:s0 $H
# Mount once; later runs rewrite the same file in place, which the mount already shows.
if ! grep -q "cdn-aussetzen-bb" /system/etc/hosts; then
  everywhere /system/bin/mount --bind $H /system/etc/hosts
fi

# 4. CA.
STORE=/system/etc/security/cacerts
APEX=/apex/com.android.conscrypt/cacerts
if [ ! -f $APEX/$CA ]; then
  mkdir -p $HERE/ca-copy
  cp $APEX/* $HERE/ca-copy/
  mount -t tmpfs tmpfs $STORE
  mv $HERE/ca-copy/* $STORE/
  cp $HERE/$CA $STORE/
  chown root:root $STORE/*; chmod 644 $STORE/*; chcon u:object_r:system_file:s0 $STORE/*
  everywhere /system/bin/mount --bind $STORE $APEX
fi

echo "block: $(iptables -S OUTPUT | grep -c "uid-owner $UID_GAME") v4 rules," \
     "$(ip6tables -S OUTPUT | grep -c "uid-owner $UID_GAME") v6 rules"
echo "redirect: $(iptables -t nat -S OUTPUT | grep -c "to-ports $PORT") rule"
echo "hosts: $(grep -c "^127.0.0.1 .*\." /system/etc/hosts) names to 127.0.0.1"
echo "CA: $(ls $APEX | wc -l) certs, ours present: $([ -f $APEX/$CA ] && echo yes || echo no)"
