# The build context is assembled by tools/image.sh from the locked Linux build.
FROM scratch
COPY root/ /
USER 1000:1000
EXPOSE 8080
ENV PP_NEXT_DATA=/data PP_NEXT_LISTEN=0.0.0.0:8080 SSL_CERT_FILE=/etc/ssl/certs/ca-certificates.crt
ENTRYPOINT ["/printpartner-next","--share"]
