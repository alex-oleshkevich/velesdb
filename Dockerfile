# Built from ready binaries, one folder per platform: `just image`, or the release workflow.
FROM --platform=$BUILDPLATFORM busybox:1.38 AS files
ARG TARGETARCH
COPY ${TARGETARCH}/velesdb /out/velesdb
RUN chmod 755 /out/velesdb && mkdir -m 700 /out/data

FROM gcr.io/distroless/cc-debian13:nonroot
LABEL org.opencontainers.image.source=https://github.com/alex-oleshkevich/velesdb
COPY --from=files /out/velesdb /usr/local/bin/velesdb
COPY --from=files --chown=65532:65532 /out/data /data
USER 65532:65532
ENV VELESDB_DATA=/data VELESDB_LISTEN=0.0.0.0:8090
VOLUME /data
EXPOSE 8090
HEALTHCHECK --interval=10s --timeout=3s --start-period=30s CMD ["velesdb", "health"]
ENTRYPOINT ["velesdb"]
CMD ["serve"]
