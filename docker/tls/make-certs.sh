#!/bin/sh
# Writes into /certs (docker/tls/certs on the host, gitignored) what is not there yet:
#   ca.pem, ca.key            the test CA
#   other-ca.pem              a CA that signed nothing here, for "unknown CA" tests
#   postgres.*, mariadb.*     server certificates for localhost and the service name
#   mysql.*                   a server certificate with no name, like MySQL's own
#   client.pem, client.key    a client certificate for the PostgreSQL user qd_cert
#   sqlserver.*               an RSA server certificate for localhost and the service name
#   qdrant.*, mongodb.*       server certificates for localhost and the service name
# A file that is missing is made again with the CA already here. Delete the folder to make a new
# CA, then restart postgres, mysql, mariadb, sqlserver, qdrant and mongodb.
set -eu
cd /certs

days=3650
key() { openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256 -out "$1" 2>/dev/null; }
rsa_key() { openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 -out "$1" 2>/dev/null; }

if [ ! -f ca.pem ] || [ ! -f ca.key ]; then
  rm -f ./*.pem ./*.key
  key ca.key
  openssl req -x509 -new -key ca.key -sha256 -days "$days" -subj "/CN=querydesk test CA" \
    -addext "basicConstraints=critical,CA:TRUE" -addext "keyUsage=critical,keyCertSign,cRLSign" \
    -out ca.pem
fi

if [ ! -f other-ca.pem ]; then
  key other-ca.key
  openssl req -x509 -new -key other-ca.key -sha256 -days "$days" -subj "/CN=querydesk other CA" \
    -addext "basicConstraints=critical,CA:TRUE" -addext "keyUsage=critical,keyCertSign,cRLSign" \
    -out other-ca.pem
  rm other-ca.key
fi

sign() {
  name=$1 subject=$2 extensions=$3 make_key=${4:-key}
  if [ -f "$name.pem" ] && [ -f "$name.key" ]; then
    return
  fi
  "$make_key" "$name.key"
  openssl req -new -key "$name.key" -subj "$subject" -out "$name.csr"
  printf '%b' "$extensions" > "$name.ext"
  openssl x509 -req -in "$name.csr" -CA ca.pem -CAkey ca.key -CAcreateserial -sha256 \
    -days "$days" -extfile "$name.ext" -out "$name.pem" 2>/dev/null
  rm "$name.csr" "$name.ext"
}

server='basicConstraints=CA:FALSE\nkeyUsage=critical,digitalSignature\nextendedKeyUsage=serverAuth\n'
sign postgres "/CN=postgres" "${server}subjectAltName=DNS:localhost,DNS:postgres\n"
sign mariadb "/CN=mariadb" "${server}subjectAltName=DNS:localhost,DNS:mariadb\n"
sign qdrant "/CN=qdrant" "${server}subjectAltName=DNS:localhost,DNS:qdrant\n"
# A replica set member shows its certificate as a client too, also when it connects to itself.
sign mongodb "/CN=mongodb" \
  'basicConstraints=CA:FALSE\nkeyUsage=critical,digitalSignature\nextendedKeyUsage=serverAuth,clientAuth\nsubjectAltName=DNS:localhost,DNS:mongodb\n'
sign mysql "/CN=MySQL_Server_8.4_Auto_Generated_Server_Certificate" "$server"
sign client "/CN=qd_cert" 'basicConstraints=CA:FALSE\nkeyUsage=critical,digitalSignature\nextendedKeyUsage=clientAuth\n'
# RSA, the key type of Microsoft's TLS guide for SQL Server on Linux.
sign sqlserver "/CN=sqlserver" \
  'basicConstraints=CA:FALSE\nkeyUsage=critical,digitalSignature,keyEncipherment\nextendedKeyUsage=serverAuth\nsubjectAltName=DNS:localhost,DNS:sqlserver\n' \
  rsa_key

rm -f ca.srl
# The servers copy their files and set the owner themselves (serve.sh); the tests read the
# client key as the user who runs them.
chmod 644 ./*.pem ./*.key
