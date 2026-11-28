#!/usr/bin/env bash
set -euo pipefail

# Runs the protocol integration tests (src/protocol/tests.rs) against real
# servers inside the Multipass VM: vsftpd for FTP and FTPS (explicit TLS,
# self-signed snakeoil certificate) and OpenSSH for SFTP. A throwaway local
# user 'cargotest' is created on first run; nothing leaves the VM.
#
# For FTPS a throwaway test CA is created and trusted inside the VM only.

VM_NAME="cargo-dev"
VM_REPO="/home/ubuntu/cargo"
FILTER="${1:-}"

multipass exec "$VM_NAME" -- bash -lc "
    set -euo pipefail
    if ! id cargotest >/dev/null 2>&1; then
        sudo DEBIAN_FRONTEND=noninteractive apt-get install -y -qq vsftpd openssh-server >/dev/null
        sudo useradd -m -s /bin/bash cargotest
        echo 'cargotest:cargotest' | sudo chpasswd
        sudo tee /etc/vsftpd.conf >/dev/null <<'CONF'
listen=YES
listen_ipv6=NO
anonymous_enable=NO
local_enable=YES
write_enable=YES
local_umask=022
chmod_enable=YES
pasv_enable=YES
pasv_min_port=40000
pasv_max_port=40100
ssl_enable=YES
allow_anon_ssl=NO
force_local_logins_ssl=NO
force_local_data_ssl=NO
require_ssl_reuse=NO
rsa_cert_file=/etc/vsftpd-it/server.pem
rsa_private_key_file=/etc/vsftpd-it/server.key
secure_chroot_dir=/var/run/vsftpd/empty
pam_service_name=vsftpd
CONF
        sudo systemctl restart vsftpd
        sudo sed -i 's/^#\\?PasswordAuthentication.*/PasswordAuthentication yes/' /etc/ssh/sshd_config
        sudo rm -f /etc/ssh/sshd_config.d/60-cloudimg-settings.conf
        sudo systemctl restart ssh
        ssh-keygen -q -t ed25519 -N '' -f ~/cargo-it-key
        sudo install -d -m 700 -o cargotest -g cargotest ~cargotest/.ssh
        sudo install -m 600 -o cargotest -g cargotest ~/cargo-it-key.pub ~cargotest/.ssh/authorized_keys
    fi

    # FTPS: a throwaway test CA (trusted system-wide inside the VM only) and a
    # server certificate for 127.0.0.1 signed by it.
    if [ ! -f /usr/local/share/ca-certificates/cargo-it-ca.crt ]; then
        sudo install -d -m 755 /etc/vsftpd-it
        cd /etc/vsftpd-it
        sudo openssl req -x509 -newkey rsa:2048 -nodes -days 3650 -subj '/CN=Cargo IT CA' \
            -keyout ca.key -out ca.pem 2>/dev/null
        sudo openssl req -newkey rsa:2048 -nodes -subj '/CN=127.0.0.1' \
            -keyout server.key -out server.csr 2>/dev/null
        printf 'subjectAltName=IP:127.0.0.1\nbasicConstraints=critical,CA:FALSE\nextendedKeyUsage=serverAuth\n' \
            | sudo tee server.ext >/dev/null
        sudo openssl x509 -req -in server.csr -CA ca.pem -CAkey ca.key -CAcreateserial \
            -days 3650 -extfile server.ext -out server.pem 2>/dev/null
        sudo chmod 600 server.key ca.key
        sudo cp ca.pem /usr/local/share/ca-certificates/cargo-it-ca.crt
        sudo update-ca-certificates >/dev/null
        sudo sed -i 's|^rsa_cert_file=.*|rsa_cert_file=/etc/vsftpd-it/server.pem|; s|^rsa_private_key_file=.*|rsa_private_key_file=/etc/vsftpd-it/server.key|' /etc/vsftpd.conf
        sudo systemctl restart vsftpd
    fi

    cd '$VM_REPO'
    APP_ID=me.rueegger.cargo GETTEXT_PACKAGE=cargo-app \\
        LOCALEDIR=/usr/local/share/locale PKGDATADIR=/usr/local/share/cargo-app \\
        CARGO_TARGET_DIR=~/build/target \\
        CARGO_IT_HOST=127.0.0.1 CARGO_IT_USER=cargotest CARGO_IT_PASS=cargotest \\
        CARGO_IT_KEY=\$HOME/cargo-it-key \\
        cargo test --locked -- --ignored --test-threads=1 $FILTER
"
