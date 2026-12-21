# The Ironwire server in an image of its own: the binary is statically
# linked, so the image holds it, its configuration, and nothing else.
# Build it with deploy/build.sh, which first copies the binary here.
FROM scratch
COPY server /server
COPY ironwire.conf /ironwire.conf
# An unprivileged user (nobody); the server needs no file but its
# configuration, and no port below 1024.
USER 65534:65534
EXPOSE 8080
ENTRYPOINT ["/server", "--config", "/ironwire.conf"]
