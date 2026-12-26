#!/bin/sh
# Starts MongoDB of the test stack: TLS with the test CA's certificate and nothing without it, users,
# and a replica set of one, which is what transactions need. ready.sh starts the set.
set -eu
dir=/run/qd-mongodb
mkdir -p "$dir"
rm -f "$dir"/*
for file in ca.pem mongodb.pem mongodb.key; do
  if [ ! -f "/tls/certs/$file" ]; then
    echo "start.sh: /tls/certs/$file is missing; start the tls-certs service first" >&2
    exit 1
  fi
done
cp /tls/certs/ca.pem "$dir/ca.pem"
cat /tls/certs/mongodb.pem /tls/certs/mongodb.key > "$dir/server.pem"
# A replica set with users wants a key its members share. This one has a single member.
head -c 756 /dev/urandom | base64 -w 0 > "$dir/member.key"
chown -R mongodb:mongodb "$dir"
chmod 700 "$dir"
chmod 400 "$dir/server.pem" "$dir/member.key"
exec docker-entrypoint.sh mongod \
  --replSet qd --keyFile "$dir/member.key" \
  --tlsMode requireTLS --tlsCertificateKeyFile "$dir/server.pem" --tlsCAFile "$dir/ca.pem" \
  --tlsAllowConnectionsWithoutCertificates --wiredTigerCacheSizeGB 0.5
