#!/bin/sh
# Health check: the login and database of init.sql answer.
for tool in /opt/mssql-tools18/bin/sqlcmd /opt/mssql-tools/bin/sqlcmd; do
  [ -x "$tool" ] && break
done
exec "$tool" -C -S 127.0.0.1 -U qd -P qd_test -d qd_test -b -l 3 -Q "SELECT 1" >/dev/null
