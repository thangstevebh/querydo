# Makes the TLS certificates of the test stack: one run, then the files are reused.
FROM alpine:3.23

RUN apk add --no-cache openssl

COPY make-certs.sh /usr/local/bin/make-certs.sh

ENTRYPOINT ["/bin/sh", "/usr/local/bin/make-certs.sh"]
