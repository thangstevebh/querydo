#!/bin/sh
# Starts a database of the test stack with TLS: copies its certificate and key
# from /tls/certs to a folder its server user owns (PostgreSQL refuses a key others can read), then
# hands over to the image's own entrypoint.
#   serve.sh <certificate name> <command of the image>…
set -eu
name=$1
shift
dir=/run/qd-tls
mkdir -p "$dir"
for file in ca.pem "$name.pem" "$name.key"; do
  if [ ! -f "/tls/certs/$file" ]; then
    echo "serve.sh: /tls/certs/$file is missing; start the tls-certs service first" >&2
    exit 1
  fi
done
cp /tls/certs/ca.pem "$dir/ca.pem"
cp "/tls/certs/$name.pem" "$dir/server.pem"
cp "/tls/certs/$name.key" "$dir/server.key"
if user=$(id -u postgres 2>/dev/null); then
  cp /tls/pg_hba.conf "$dir/pg_hba.conf"
else
  user=$(id -u mysql)
fi
chown -R "$user:$user" "$dir"
chmod 700 "$dir"
chmod 600 "$dir/server.key"
exec docker-entrypoint.sh "$@"
