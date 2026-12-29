# Built from ready binaries, one folder per platform: `just image`, or the release workflow.
FROM --platform=$BUILDPLATFORM busybox:1.38 AS files
ARG TARGETARCH
COPY ${TARGETARCH}/velesdb /out/velesdb
RUN chmod 755 /out/velesdb && mkdir -m 700 /out/data

FROM --platform=$BUILDPLATFORM busybox:1.38 AS panel-files
ARG TARGETARCH
COPY ${TARGETARCH}/velesdb-panel /out/velesdb-panel
ADD https://github.com/psviderski/uncloud/releases/download/v0.20.0/uc_linux_${TARGETARCH}.tar.gz /uc.tar.gz
RUN case "$TARGETARCH" in \
      amd64) sum=cc70dd68d3eb3323736f00266eb5f04b93ee6fdd119732f18492e11ef98530a8 ;; \
      arm64) sum=31938cf3a85d96968b197ef6c964f7de02f232a9f3cf40434df10a610b245915 ;; \
    esac && echo "$sum  /uc.tar.gz" | sha256sum -c && tar -xzf /uc.tar.gz -C /out uc && chmod 755 /out/*

# The panel for Uncloud, `--target panel`. Docker Compose hosts need the panel on the machine itself.
FROM gcr.io/distroless/cc-debian13:nonroot AS panel
LABEL org.opencontainers.image.source=https://github.com/alex-oleshkevich/velesdb
COPY --from=panel-files /out/ /usr/local/bin/
COPY --from=files --chown=65532:65532 /out/data /data
USER 65532:65532
ENV VELESDB_DATA=/data VELESDB_LISTEN=0.0.0.0:8091
VOLUME /data
EXPOSE 8091
ENTRYPOINT ["velesdb-panel"]
CMD ["serve"]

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
