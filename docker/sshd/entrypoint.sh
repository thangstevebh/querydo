#!/bin/sh
# Makes the host key and the client keys once, in the mounted /keys (docker/sshd/keys on the
# host, gitignored), so the host key stays the same across restarts and tests can read them.
set -eu

keys=/keys
mkdir -p "$keys"
host_key=${HOST_KEY:-ssh_host_ed25519_key}

[ -f "$keys/$host_key" ] ||
    ssh-keygen -q -t ed25519 -N '' -C querydesk-test-host -f "$keys/$host_key"

client_key() {
    name=$1 type=$2 passphrase=$3
    shift 3
    [ -f "$keys/$name" ] ||
        ssh-keygen -q -t "$type" -N "$passphrase" -C "querydesk-test-$name" -f "$keys/$name" "$@"
}

client_key id_ed25519 ed25519 ''
client_key id_ed25519_passphrase ed25519 qd_test_passphrase
client_key id_rsa rsa '' -b 3072
client_key id_rsa_passphrase rsa qd_test_passphrase -b 3072
client_key id_rsa_pem rsa '' -b 3072 -m PEM
client_key id_ecdsa ecdsa '' -b 256
client_key id_ecdsa_passphrase ecdsa qd_test_passphrase -b 256
# One P-256 key in 256 has a private number that starts with a zero byte, which the OpenSSH
# format leaves out. ssh-keygen cannot be asked for such a key, so its number is written here.
short_ecdsa_key() {
    name=$1 passphrase=$2
    [ -f "$keys/$name" ] && return
    made=$(mktemp -d)
    {
        echo '-----BEGIN EC PRIVATE KEY-----'
        {
            printf '\060\061\002\001\001\004\040\000'
            printf 'querydo-test-short-scalar-00001'
            printf '\240\012\006\010\052\206\110\316\075\003\001\007'
        } | base64
        echo '-----END EC PRIVATE KEY-----'
    } >"$made/key"
    chmod 600 "$made/key"
    ssh-keygen -q -p -P '' -N "$passphrase" -f "$made/key" >/dev/null
    ssh-keygen -y -P "$passphrase" -f "$made/key" >"$keys/$name.pub"
    mv "$made/key" "$keys/$name"
    rm -r "$made"
}

short_ecdsa_key id_ecdsa_short ''
short_ecdsa_key id_ecdsa_short_passphrase qd_test_passphrase
# Never authorized: a key the server refuses.
client_key id_ed25519_refused ed25519 ''
chmod 600 "$keys"/id_* "$keys"/ssh_host_*_key

install -m 600 "$keys/$host_key" /etc/ssh/ssh_host_ed25519_key
install -m 644 "$keys/$host_key.pub" /etc/ssh/ssh_host_ed25519_key.pub

if [ -n "${PASSWORD:-}" ]; then
    for user in qd qd_noforward qd_kbd; do
        echo "$user:$PASSWORD" | chpasswd
    done
fi

for user in qd qd_noforward; do
    home=/home/$user
    install -d -m 700 -o "$user" -g "$user" "$home/.ssh"
    for pub in "$keys"/id_*.pub; do
        case $pub in *_refused.pub) continue ;; esac
        cat "$pub"
    done >"$home/.ssh/authorized_keys"
    chown "$user:$user" "$home/.ssh/authorized_keys"
    chmod 600 "$home/.ssh/authorized_keys"
done

exec /usr/sbin/sshd.pam -D -e
