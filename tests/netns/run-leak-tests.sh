#!/usr/bin/env bash
# ==============================================================================
# tests/netns/run-leak-tests.sh
# Изолированный netns-стенд для проверки Kill Switch (G1, G5, G6, G9)
# Требует прав root (sudo) и установленного nftables (nft) + iproute2 (ip).
# ==============================================================================

set -euo pipefail

if [ "$(id -u)" -ne 0 ]; then
    echo "ERROR: run-leak-tests.sh requires root privileges (sudo)." >&2
    exit 1
fi

for bin in ip nft python3; do
    if ! command -v "$bin" >/dev/null 2>&1; then
        echo "ERROR: required tool '$bin' is missing." >&2
        exit 1
    fi
done

NS_CLIENT="vrxx-ns-client"
NS_ISP="vrxx-ns-isp"
VETH_CLIENT="veth-vrxx-c"
VETH_ISP="veth-vrxx-i"
STATE_DIR="$(mktemp -d)"

cleanup() {
    ip netns del "$NS_CLIENT" 2>/dev/null || true
    ip netns del "$NS_ISP" 2>/dev/null || true
    rm -rf "$STATE_DIR"
}
trap cleanup EXIT

echo "▶ Setting up isolated netns topology ($NS_CLIENT <-> $NS_ISP)..."
ip netns add "$NS_CLIENT"
ip netns add "$NS_ISP"

ip link add "$VETH_CLIENT" type veth peer name "$VETH_ISP"
ip link set "$VETH_CLIENT" netns "$NS_CLIENT"
ip link set "$VETH_ISP" netns "$NS_ISP"

ip -n "$NS_ISP" link set lo up
ip -n "$NS_ISP" addr add 10.200.0.1/24 dev "$VETH_ISP"
ip -n "$NS_ISP" addr add fd00:200::1/64 dev "$VETH_ISP"
ip -n "$NS_ISP" link set "$VETH_ISP" up

ip -n "$NS_CLIENT" link set lo up
ip -n "$NS_CLIENT" addr add 10.200.0.2/24 dev "$VETH_CLIENT"
ip -n "$NS_CLIENT" addr add fd00:200::2/64 dev "$VETH_CLIENT"
ip -n "$NS_CLIENT" link set "$VETH_CLIENT" up
ip -n "$NS_CLIENT" route add default via 10.200.0.1
ip -n "$NS_CLIENT" -6 route add default via fd00:200::1

# Поднимаем HTTP-заглушку в ns-isp на :8080
ip netns exec "$NS_ISP" python3 -m http.server 8080 --bind 10.200.0.1 >/dev/null 2>&1 &
ISP_HTTP_PID=$!
trap 'kill "$ISP_HTTP_PID" 2>/dev/null || true; cleanup' EXIT
sleep 0.5

echo "▶ [Baseline] Verifying connectivity before Kill Switch..."
ip netns exec "$NS_CLIENT" python3 -c "import urllib.request; urllib.request.urlopen('http://10.200.0.1:8080/', timeout=2).read()" >/dev/null

echo "▶ [G1/G5/G6] Engaging inet vrxx_killswitch in $NS_CLIENT..."
ip netns exec "$NS_CLIENT" nft -f - <<'EOF'
table inet vrxx_killswitch {}
flush table inet vrxx_killswitch
table inet vrxx_killswitch {
    counter dropped_packets {}
    chain output {
        type filter hook output priority -100; policy drop;
        oifname "lo" accept
        meta nfproto ipv6 counter name dropped_packets drop
        oifname "vrxx-tun" accept
        meta mark 0x00000255 accept
        udp sport 68 udp dport 67 accept
        counter name dropped_packets drop
    }
}
EOF

echo "▶ Testing loopback works under Kill Switch..."
ip netns exec "$NS_CLIENT" ping -c 1 -W 1 127.0.0.1 >/dev/null

echo "▶ Testing direct IPv4 HTTP outside tunnel is blocked..."
if ip netns exec "$NS_CLIENT" python3 -c "import urllib.request; urllib.request.urlopen('http://10.200.0.1:8080/', timeout=1)" >/dev/null 2>&1; then
    echo "FAIL: IPv4 traffic leaked outside tunnel!" >&2
    exit 1
fi

echo "▶ Testing direct DNS (:53) outside tunnel is blocked..."
if ip netns exec "$NS_CLIENT" python3 -c "import socket; s=socket.socket(socket.AF_INET, socket.SOCK_DGRAM); s.settimeout(1); s.sendto(b'dns', ('10.200.0.1', 53))" >/dev/null 2>&1; then
    echo "FAIL: UDP :53 DNS packet was not dropped!" >&2
    exit 1
fi

echo "▶ Testing IPv6 outside tunnel is blocked..."
if ip netns exec "$NS_CLIENT" ping -6 -c 1 -W 1 fd00:200::1 >/dev/null 2>&1; then
    echo "FAIL: IPv6 packet leaked outside tunnel!" >&2
    exit 1
fi

DROPPED=$(ip netns exec "$NS_CLIENT" nft -j list counter inet vrxx_killswitch dropped_packets | python3 -c "import json,sys; d=json.load(sys.stdin); print(next(x['counter']['packets'] for x in d['nftables'] if 'counter' in x))")
echo "  dropped_packets counter = $DROPPED"
if [ "$DROPPED" -lt 2 ]; then
    echo "FAIL: Expected dropped_packets >= 2, got $DROPPED" >&2
    exit 1
fi

echo "▶ [G9] Releasing Kill Switch and verifying connectivity restores..."
ip netns exec "$NS_CLIENT" nft delete table inet vrxx_killswitch
ip netns exec "$NS_CLIENT" python3 -c "import urllib.request; urllib.request.urlopen('http://10.200.0.1:8080/', timeout=2).read()" >/dev/null

echo "🎉 ALL NETNS LEAK TESTS PASSED!"
