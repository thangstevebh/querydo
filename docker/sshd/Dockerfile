# SSH server for the tunnel tests. Keys are made by entrypoint.sh on the first start.
FROM alpine:3.23

RUN apk add --no-cache openssh-server-pam openssh-keygen \
    && for user in qd qd_noforward qd_kbd; do \
         adduser -D -s /bin/sh "$user" && echo "$user:qd_test" | chpasswd; \
       done

COPY sshd_config /etc/ssh/sshd_config
COPY entrypoint.sh /usr/local/bin/entrypoint.sh

EXPOSE 22
ENTRYPOINT ["/bin/sh", "/usr/local/bin/entrypoint.sh"]
