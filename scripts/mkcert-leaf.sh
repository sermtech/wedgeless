#!/usr/bin/env bash
# A leaf certificate signed by this PC's mkcert root CA, which the owner's phones already trust (CORE-API 11): writes
# key.pem and cert.pem in <out dir> for `wedgeless --tls-cert <dir>/cert.pem --tls-key <dir>/key.pem`. The mkcert folder
# is only read (the serial file lives in <out dir>).
# usage: scripts/mkcert-leaf.sh <out dir> [IP:192.168.1.50 | DNS:stage.local ...]
set -euo pipefail
out=${1:?usage: scripts/mkcert-leaf.sh <out dir> [IP:x | DNS:x ...]}
shift
ca_dir="${LOCALAPPDATA:-}/mkcert"
ca_cert="$ca_dir/rootCA.pem"
ca_key="$ca_dir/rootCA-key.pem"
for f in "$ca_cert" "$ca_key"; do
  if [ ! -f "$f" ]; then
    echo "mkcert-leaf: $f is missing: run mkcert -install on this PC first" >&2
    exit 1
  fi
done
if ! command -v openssl > /dev/null; then
  echo "mkcert-leaf: openssl is not on PATH" >&2
  exit 1
fi

host=${COMPUTERNAME:-$(hostname)}
# The names a phone uses: localhost on this PC and every LAN address it can reach (the host name too).
sans="DNS:localhost,DNS:$host,IP:127.0.0.1"
while IFS= read -r ip; do
  if [ -n "$ip" ]; then
    sans="$sans,IP:$ip"
  fi
done < <(powershell -NoProfile -Command \
  '(Get-NetIPAddress -AddressFamily IPv4 | Where-Object { $_.IPAddress -ne "127.0.0.1" -and $_.IPAddress -notlike "169.254.*" }).IPAddress' | tr -d '\r')
for san in "$@"; do
  sans="$sans,$san"
done

mkdir -p "$out"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
cat > "$tmp/ext.cnf" <<EOF
basicConstraints=CA:FALSE
keyUsage=digitalSignature,keyEncipherment
extendedKeyUsage=serverAuth
subjectAltName=$sans
EOF
cat > "$tmp/req.cnf" <<EOF
[req]
distinguished_name = dn
prompt = no
[dn]
CN = $host
EOF
openssl req -new -newkey rsa:2048 -nodes -sha256 -config "$tmp/req.cnf" -keyout "$out/key.pem" -out "$tmp/leaf.csr"
# 825 days: the longest an iOS device accepts for a TLS server certificate. The serial file stays beside the pair.
serial=(-CAserial "$out/ca.srl")
if [ ! -f "$out/ca.srl" ]; then
  serial+=(-CAcreateserial)
fi
openssl x509 -req -in "$tmp/leaf.csr" -CA "$ca_cert" -CAkey "$ca_key" "${serial[@]}" -days 825 -sha256 \
  -extfile "$tmp/ext.cnf" -out "$out/cert.pem"
echo "mkcert-leaf: $out/key.pem and $out/cert.pem ($sans)"
