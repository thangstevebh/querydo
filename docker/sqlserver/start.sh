#!/bin/sh
# Starts SQL Server of the test stack with the test CA's certificate, TLS not forced,
# then makes the database qd_test and the login qd once (init.sql).
set -eu
dir=/var/opt/mssql/qd-tls
for file in sqlserver.pem sqlserver.key; do
  if [ ! -f "/tls/certs/$file" ]; then
    echo "start.sh: /tls/certs/$file is missing; start the tls-certs service first" >&2
    exit 1
  fi
done
mkdir -p "$dir"
cp /tls/certs/sqlserver.pem "$dir/server.pem"
cp /tls/certs/sqlserver.key "$dir/server.key"
chmod 600 "$dir/server.key"
cat > /var/opt/mssql/mssql.conf <<CONF
[network]
tlscert = $dir/server.pem
tlskey = $dir/server.key
forceencryption = 0

[memory]
memorylimitmb = 2048
CONF

/opt/mssql/bin/sqlservr &
pid=$!
trap 'kill -TERM "$pid"; wait "$pid"; exit 0' TERM INT

# SQL Server 2019 images may only have the older tools.
for tool in /opt/mssql-tools18/bin/sqlcmd /opt/mssql-tools/bin/sqlcmd; do
  [ -x "$tool" ] && break
done
sqlcmd() { "$tool" -C -S 127.0.0.1 -U sa -P "$MSSQL_SA_PASSWORD" -b "$@"; }
tries=0
until sqlcmd -Q "SELECT 1" >/dev/null 2>&1; do
  tries=$((tries + 1))
  if [ "$tries" -ge 120 ] || ! kill -0 "$pid" 2>/dev/null; then
    echo "start.sh: SQL Server did not answer" >&2
    exit 1
  fi
  sleep 1
done
sqlcmd -i /qd/init.sql
wait "$pid"
