# Builds Arke for browsers: docker build -f web/Dockerfile --build-arg VERSION=0.15.0 --output <folder> .
FROM rust:1-bookworm AS lock
COPY Cargo.lock /
RUN awk -F '"' '$1 == "name = " { found = $2 == "wasm-bindgen" } found && $1 == "version = " { print $2; exit }' \
  /Cargo.lock > /wasm-bindgen

FROM rust:1-bookworm AS tools
RUN apt-get update && apt-get install -y --no-install-recommends brotli fonts-inter && rm -rf /var/lib/apt/lists/*
# The one in Debian is too old and breaks the program.
RUN curl -fsSLo /tmp/binaryen.tar.gz \
    https://github.com/WebAssembly/binaryen/releases/download/version_133/binaryen-version_133-x86_64-linux.tar.gz \
  && echo '2dc9c7813f5375db93d96ead4b78222fcc3e2677bbb832297af4797782a37489  /tmp/binaryen.tar.gz' | sha256sum -c \
  && tar -xzf /tmp/binaryen.tar.gz -C /opt && rm /tmp/binaryen.tar.gz
# The version in Cargo.lock: both halves have to be the same.
COPY --from=lock /wasm-bindgen /
RUN cargo install --locked --root /usr/local "wasm-bindgen-cli@$(cat /wasm-bindgen)"

FROM tools AS build
WORKDIR /arke
COPY . .
RUN bash web/prepare.sh /crates
ARG VERSION
ENV ARKE_VERSION=$VERSION ARKE_CHANNEL=stable ARKE_COMMIT=web
RUN bash web/cargo.sh /crates rustc -p arke-app --lib --crate-type cdylib --release --target-dir /target
RUN mkdir -p /out/fonts \
  && wasm-bindgen --target web --no-typescript --out-dir /out --out-name arke_web \
    /target/wasm32-unknown-unknown/release/arke_app.wasm \
  && cp /usr/share/fonts/opentype/inter/Inter-Regular.otf /usr/share/fonts/opentype/inter/Inter-Medium.otf \
    /usr/share/fonts/opentype/inter/Inter-SemiBold.otf /usr/share/fonts/opentype/inter/Inter-Bold.otf /out/fonts/
RUN /opt/binaryen-version_133/bin/wasm-opt -Os --enable-threads --enable-bulk-memory --enable-bulk-memory-opt \
    --enable-mutable-globals --enable-reference-types --enable-sign-ext --enable-nontrapping-float-to-int \
    --enable-multivalue --enable-simd /out/arke_web_bg.wasm -o /tmp/small.wasm \
  && mv /tmp/small.wasm /out/arke_web_bg.wasm
RUN cp web/worker.js /out/ && cat THIRD_PARTY_NOTICES.md THIRD_PARTY_LICENSES.md > /out/licenses.txt
RUN find /out -type f -exec brotli -q 11 -w 24 -k {} +

FROM scratch
COPY --from=build /out /
