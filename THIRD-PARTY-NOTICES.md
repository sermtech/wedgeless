# Third-party notices

Wedgeless is licensed under the GNU Affero General Public License, version 3 (see LICENSE). The copyright holder also offers it
under a separate commercial license; see README.md. This file lists the code and designs from other people that a Wedgeless
build contains. It does not replace the license files in each package: a crate's own license text is in its package on
crates.io (and in its repository), and an npm package's in its folder under web/node_modules after `npm ci`.

Source code: https://github.com/sermtech/wedgeless

## 1. Steinberg ASIO SDK 2.3.4 (builds with the `asio` feature, the default on Windows)

The ASIO build compiles files of Steinberg's ASIO SDK (through the `asio-sys` crate, which finds the SDK at CPAL_ASIO_DIR or
downloads it). The SDK is licensed by Steinberg under the Steinberg ASIO License or, alternatively, the GNU General Public
License version 3. Wedgeless uses the GPLv3 option: GPLv3 section 13 lets a GPLv3 work be combined with an AGPLv3 work, and
the whole program is conveyed under AGPL-3.0 with its Corresponding Source. A build with ASIO therefore needs the SDK files it
compiles to travel with its source. This repository does not contain the SDK; whoever conveys an ASIO build must also offer
the SDK files that went into it. Build with `--no-default-features` to leave ASIO out.

ASIO is a registered trademark of Steinberg Media Technologies GmbH.

The helper files host/asiodrivers.cpp, host/ASIOConvertSamples.cpp and host/pc/asiolist.cpp carry this notice:

> (c) 2025, Steinberg Media Technologies GmbH, All Rights Reserved
>
> Redistribution and use in source and binary forms, with or without modification, are permitted provided that the following
> conditions are met:
>
> * Redistributions of source code must retain the above copyright notice, this list of conditions and the following disclaimer.
> * Redistributions in binary form must reproduce the above copyright notice, this list of conditions and the following
>   disclaimer in the documentation and/or other materials provided with the distribution.
> * Neither the name of the Steinberg Media Technologies nor the names of its contributors may be used to endorse or promote
>   products derived from this software without specific prior written permission.
>
> THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING,
> BUT NOT LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT
> SHALL THE COPYRIGHT OWNER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL
> DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS
> INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING
> NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.

The SDK files common/combase.cpp and common/dllentry.cpp carry: "Copyright (c) 1992 - 1996 Microsoft Corporation. All Rights
Reserved." with a warranty disclaimer.

FlexASIO is a separate ASIO driver that Wedgeless can write a settings file for. It is not part of Wedgeless.

## 2. Code and designs inside wl-dsp (engine/crates/wl-dsp)

### Signalsmith DSP library (MIT)

The limiter's box-filter ratios (0.404078562416 and 0.334851475794, depth 3) are the values of BoxStackFilter::optimalRatios in
the Signalsmith DSP library. The limiter code itself is independent.

Copyright (c) 2021 Geraint Luff / Signalsmith Audio Ltd.

Permission is hereby granted, free of charge, to any person obtaining a copy of this software and associated documentation files (the "Software"), to deal in the Software without restriction, including without limitation the rights to use, copy, modify, merge, publish, distribute, sublicense, and/or sell copies of the Software, and to permit persons to whom the Software is furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.

### Voxengo biquad design (MIT)

The EQ's bell, notch and band-pass designs follow Aleksey Vaneev's biquad_voxengo.h v1.5
(https://github.com/avaneev/biquad-voxengo), implemented in engine/crates/wl-dsp/src/modules/eq.rs and
web/src/desk/curves.ts. The notice is also at the top of eq.rs.

Copyright (c) 2026 Aleksey Vaneev

Permission is hereby granted, free of charge, to any person obtaining a copy of this software and associated documentation files (the "Software"), to deal in the Software without restriction, including without limitation the rights to use, copy, modify, merge, publish, distribute, sublicense, and/or sell copies of the Software, and to permit persons to whom the Software is furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.

### Acknowledgements (no license duty)

Martin Vicanek (matched shelves), Jot and Chaigne (feedback delay network reverb), Geraint Luff ("Let's write a reverb"),
the zita-rev1 documentation, and Robert Bristow-Johnson's Audio EQ Cookbook.

## 3. Rust crates in the Windows build

Every crate below is used under the license shown. Licenses with an OR are used under the first named option that suits the
build. Full license texts are in each crate's package. Notes on the ones with special terms:

- **MPL-2.0**: symphonia, symphonia-core, symphonia-codec-pcm, symphonia-format-riff, symphonia-metadata
  (https://github.com/pdeljanov/Symphonia). Wedgeless uses them unmodified as separate crates; their source is at that
  address and on crates.io. The Mozilla Public License 2.0 text is at https://www.mozilla.org/MPL/2.0/.
- **Signalsmith Stretch** (Geraint Luff / Signalsmith Audio Ltd, 2022, MIT), through the signalsmith-stretch crate (Colin Marc, 2024, MIT).
- **BSD-3-Clause**: curve25519-dalek and x25519-dalek (dalek-cryptography), subtle, matchit (with its MIT part).
- **ISC, OpenSSL and BoringSSL parts**: ring, aws-lc-rs and aws-lc-sys (via rcgen and str0m's crypto), rustls-webpki, untrusted.
- **Unicode-3.0**: unicode-ident. **Zlib**: zlib-rs.

- aead@0.6.1: MIT OR Apache-2.0
- aes@0.9.4: MIT OR Apache-2.0
- aes-gcm@0.11.1: Apache-2.0 OR MIT
- aho-corasick@1.1.5: Unlicense OR MIT
- arrayvec@0.7.8: MIT OR Apache-2.0
- asio-sys@0.4.0: Apache-2.0
- atomic-waker@1.1.2: Apache-2.0 OR MIT
- audioadapter@5.0.0: MIT OR Apache-2.0
- audioadapter-buffers@5.2.0: MIT OR Apache-2.0
- audioadapter-sample@5.2.0: MIT OR Apache-2.0
- audio-codec-algorithms@0.8.1: 0BSD OR Apache-2.0
- aws-lc-rs@1.19.0: ISC AND (Apache-2.0 OR ISC)
- aws-lc-sys@0.47.0: ISC AND (Apache-2.0 OR ISC) AND Apache-2.0 AND MIT AND BSD-3-Clause AND (Apache-2.0 OR ISC OR MIT) AND (Apache-2.0 OR ISC OR MIT-0)
- axum@0.8.9: MIT
- axum-core@0.5.6: MIT
- base16ct@1.0.0: Apache-2.0 OR MIT
- base64@0.22.1: MIT OR Apache-2.0
- base64@0.23.1: MIT OR Apache-2.0
- base64ct@1.8.3: Apache-2.0 OR MIT
- bitflags@2.13.2: MIT OR Apache-2.0
- bit-set@0.8.0: Apache-2.0 OR MIT
- bit-vec@0.8.0: Apache-2.0 OR MIT
- block-buffer@0.10.4: MIT OR Apache-2.0
- block-buffer@0.12.1: MIT OR Apache-2.0
- bumpalo@3.20.4: MIT OR Apache-2.0
- bytemuck@1.25.2: Zlib OR Apache-2.0 OR MIT
- bytes@1.12.2: MIT
- ccm@0.6.1: Apache-2.0 OR MIT
- cfg-if@1.0.5: MIT OR Apache-2.0
- chacha20@0.10.2: MIT OR Apache-2.0
- chacha20poly1305@0.11.0: Apache-2.0 OR MIT
- cipher@0.5.2: MIT OR Apache-2.0
- cmov@0.5.4: Apache-2.0 OR MIT
- combine@4.6.9: MIT
- constant_time_eq@0.6.2: CC0-1.0 OR MIT-0 OR Apache-2.0
- const-oid@0.10.3: Apache-2.0 OR MIT
- cpal@0.18.2: Apache-2.0
- cpubits@0.1.1: MIT OR Apache-2.0
- cpufeatures@0.2.17: MIT OR Apache-2.0
- cpufeatures@0.3.1: MIT OR Apache-2.0
- crc@3.4.0: MIT OR Apache-2.0
- crc32fast@1.5.6: MIT OR Apache-2.0
- crc-catalog@2.5.0: MIT OR Apache-2.0
- crypto-bigint@0.7.11: Apache-2.0 OR MIT
- crypto-common@0.1.7: MIT OR Apache-2.0
- crypto-common@0.2.2: MIT OR Apache-2.0
- ctr@0.10.1: MIT OR Apache-2.0
- ctutils@0.4.8: Apache-2.0 OR MIT
- curve25519-dalek@5.1.0: BSD-3-Clause
- curve25519-dalek-derive@0.1.1: MIT/Apache-2.0
- dasp@0.11.0: MIT OR Apache-2.0
- dasp_envelope@0.11.0: MIT OR Apache-2.0
- dasp_frame@0.11.0: MIT OR Apache-2.0
- dasp_interpolate@0.11.0: MIT OR Apache-2.0
- dasp_peak@0.11.0: MIT OR Apache-2.0
- dasp_ring_buffer@0.11.0: MIT OR Apache-2.0
- dasp_rms@0.11.0: MIT OR Apache-2.0
- dasp_sample@0.11.0: MIT OR Apache-2.0
- dasp_signal@0.11.0: MIT OR Apache-2.0
- dasp_slice@0.11.0: MIT OR Apache-2.0
- dasp_window@0.11.1: MIT OR Apache-2.0
- data-encoding@2.11.1: MIT
- der@0.8.3: Apache-2.0 OR MIT
- der_derive@0.8.0: Apache-2.0 OR MIT
- deranged@0.5.9: MIT OR Apache-2.0
- digest@0.10.7: MIT OR Apache-2.0
- digest@0.11.3: MIT OR Apache-2.0
- dimpl@0.9.0: MIT OR Apache-2.0
- ecdsa@0.17.0: Apache-2.0 OR MIT
- elliptic-curve@0.14.3: Apache-2.0 OR MIT
- equivalent@1.0.3: Apache-2.0 OR MIT
- extended@0.1.0: MIT
- fancy-regex@0.20.2: MIT
- fastrand@2.5.0: Apache-2.0 OR MIT
- ff@0.14.0: MIT/Apache-2.0
- flagset@0.4.7: Apache-2.0
- flate2@1.1.11: MIT OR Apache-2.0
- form_urlencoded@1.2.3: MIT OR Apache-2.0
- futures-core@0.3.34: MIT OR Apache-2.0
- futures-sink@0.3.34: MIT OR Apache-2.0
- futures-task@0.3.34: MIT OR Apache-2.0
- futures-util@0.3.34: MIT OR Apache-2.0
- generic-array@0.14.7: MIT
- getrandom@0.2.17: MIT OR Apache-2.0
- getrandom@0.3.4: MIT OR Apache-2.0
- getrandom@0.4.3: MIT OR Apache-2.0
- ghash@0.6.0: Apache-2.0 OR MIT
- group@0.14.0: MIT/Apache-2.0
- hashbrown@0.17.2: MIT OR Apache-2.0
- hkdf@0.13.0: MIT OR Apache-2.0
- hmac@0.13.0: MIT OR Apache-2.0
- hound@3.5.1: Apache-2.0
- http@1.5.0: MIT OR Apache-2.0
- httparse@1.10.1: MIT OR Apache-2.0
- http-body@1.1.0: MIT
- http-body-util@0.1.5: MIT
- httpdate@1.0.3: MIT OR Apache-2.0
- http-range-header@0.4.2: MIT
- hybrid-array@0.4.15: MIT OR Apache-2.0
- hyper@1.13.0: MIT
- hyper-util@0.1.21: MIT
- if-addrs@0.13.4: MIT OR BSD-3-Clause
- indexmap@2.14.2: Apache-2.0 OR MIT
- inout@0.2.6: MIT OR Apache-2.0
- is@0.12.1: MIT OR Apache-2.0
- itoa@1.0.19: MIT OR Apache-2.0
- lazy_static@1.5.1: MIT OR Apache-2.0
- lock_api@0.4.14: MIT OR Apache-2.0
- log@0.4.35: MIT OR Apache-2.0
- matchit@0.8.4: MIT AND BSD-3-Clause
- memchr@2.8.3: Unlicense OR MIT
- midir@0.11.2: MIT
- mime@0.3.18: MIT OR Apache-2.0
- mime_guess@2.0.5: MIT
- mio@1.2.5: MIT
- nom@8.0.0: MIT
- num-complex@0.4.6: MIT OR Apache-2.0
- num-conv@0.2.2: MIT OR Apache-2.0
- num-derive@0.4.2: MIT OR Apache-2.0
- num-integer@0.1.47: MIT OR Apache-2.0
- num-traits@0.2.19: MIT OR Apache-2.0
- once_cell@1.21.4: MIT OR Apache-2.0
- p256@0.14.0: Apache-2.0 OR MIT
- p384@0.14.0: Apache-2.0 OR MIT
- parking_lot@0.12.5: MIT OR Apache-2.0
- parking_lot_core@0.9.12: MIT OR Apache-2.0
- pem@4.0.0: MIT
- pem-rfc7468@1.0.0: Apache-2.0 OR MIT
- percent-encoding@2.3.2: MIT OR Apache-2.0
- pin-project-lite@0.2.18: Apache-2.0 OR MIT
- pkcs8@0.11.0: Apache-2.0 OR MIT
- poly1305@0.9.1: Apache-2.0 OR MIT
- polyval@0.7.3: Apache-2.0 OR MIT
- powerfmt@0.2.1: MIT OR Apache-2.0
- ppv-lite86@0.2.21: MIT OR Apache-2.0
- primal-check@0.3.4: MIT OR Apache-2.0
- primefield@0.14.0: Apache-2.0 OR MIT
- primeorder@0.14.0: Apache-2.0 OR MIT
- proc-macro2@1.0.107: MIT OR Apache-2.0
- quote@1.0.47: MIT OR Apache-2.0
- rand@0.10.4: MIT OR Apache-2.0
- rand@0.9.5: MIT OR Apache-2.0
- rand_chacha@0.9.0: MIT OR Apache-2.0
- rand_core@0.10.1: MIT OR Apache-2.0
- rand_core@0.9.5: MIT OR Apache-2.0
- rcgen@0.14.10: MIT OR Apache-2.0
- realfft@3.5.1: MIT
- regex-automata@0.4.19: MIT OR Apache-2.0
- regex-lite@0.1.9: MIT OR Apache-2.0
- regex-syntax@0.8.12: MIT OR Apache-2.0
- rfc6979@0.6.0: Apache-2.0 OR MIT
- ring@0.17.14: Apache-2.0 AND ISC
- rtrb@0.3.6: MIT OR Apache-2.0
- rubato@5.1.0: MIT OR Apache-2.0
- rustc-hash@2.1.3: Apache-2.0 OR MIT
- rustfft@6.4.1: MIT OR Apache-2.0
- rustls@0.23.46: Apache-2.0 OR ISC OR MIT
- rustls-pki-types@1.16.0: MIT OR Apache-2.0
- rustls-webpki@0.103.17: ISC
- ryu@1.0.23: Apache-2.0 OR BSL-1.0
- scopeguard@1.2.0: MIT OR Apache-2.0
- sctp-proto@0.10.9: MIT OR Apache-2.0
- sec1@0.8.1: Apache-2.0 OR MIT
- serde@1.0.229: MIT OR Apache-2.0
- serde_core@1.0.229: MIT OR Apache-2.0
- serde_derive@1.0.229: MIT OR Apache-2.0
- serde_json@1.0.157: MIT OR Apache-2.0
- serde_path_to_error@0.1.20: MIT OR Apache-2.0
- serde_urlencoded@0.7.1: MIT/Apache-2.0
- sha1@0.10.7: MIT OR Apache-2.0
- sha1@0.11.0: MIT OR Apache-2.0
- sha2@0.11.2: MIT OR Apache-2.0
- signalsmith-stretch@0.1.3: MIT
- signature@3.0.0: Apache-2.0 OR MIT
- simd-adler32@0.3.10: MIT
- slab@0.4.12: MIT
- smallvec@1.16.6: MIT OR Apache-2.0
- socket2@0.6.5: MIT OR Apache-2.0
- spki@0.8.1: Apache-2.0 OR MIT
- str0m@0.26.0: MIT OR Apache-2.0
- str0m-proto@0.8.0: MIT OR Apache-2.0
- str0m-rust-crypto@0.7.0: MIT OR Apache-2.0
- strength_reduce@0.2.4: MIT OR Apache-2.0
- subtle@2.6.1: BSD-3-Clause
- symphonia@0.6.1: MPL-2.0
- symphonia-codec-pcm@0.6.1: MPL-2.0
- symphonia-core@0.6.1: MPL-2.0
- symphonia-format-riff@0.6.1: MPL-2.0
- symphonia-metadata@0.6.1: MPL-2.0
- syn@2.0.119: MIT OR Apache-2.0
- syn@3.0.10: MIT OR Apache-2.0
- sync_wrapper@1.0.2: Apache-2.0
- thiserror@2.0.21: MIT OR Apache-2.0
- thiserror-impl@2.0.21: MIT OR Apache-2.0
- time@0.3.55: MIT OR Apache-2.0
- time-core@0.1.9: MIT OR Apache-2.0
- tokio@1.54.1: MIT
- tokio-macros@2.7.2: MIT
- tokio-rustls@0.26.6: MIT OR Apache-2.0
- tokio-tungstenite@0.29.0: MIT
- tokio-util@0.7.20: MIT
- tower@0.5.3: MIT
- tower-http@0.6.11: MIT
- tower-layer@0.3.3: MIT
- tower-service@0.3.3: MIT
- tracing@0.1.44: MIT
- tracing-attributes@0.1.31: MIT
- tracing-core@0.1.36: MIT
- transpose@0.2.3: MIT OR Apache-2.0
- tungstenite@0.29.0: MIT OR Apache-2.0
- typed-path@0.13.0: MIT OR Apache-2.0
- typenum@1.20.1: MIT OR Apache-2.0
- unicase@2.10.0: MIT OR Apache-2.0
- unicode-ident@1.0.27: (MIT OR Apache-2.0) AND Unicode-3.0
- universal-hash@0.6.1: MIT OR Apache-2.0
- untrusted@0.9.0: ISC
- visibility@0.1.1: Zlib OR MIT OR Apache-2.0
- windowfunctions@0.1.1: MIT
- windows@0.62.2: MIT OR Apache-2.0
- windows_x86_64_msvc@0.52.6: MIT OR Apache-2.0
- windows-collections@0.3.2: MIT OR Apache-2.0
- windows-core@0.62.2: MIT OR Apache-2.0
- windows-future@0.3.2: MIT OR Apache-2.0
- windows-implement@0.60.2: MIT OR Apache-2.0
- windows-interface@0.59.3: MIT OR Apache-2.0
- windows-link@0.2.1: MIT OR Apache-2.0
- windows-numerics@0.3.1: MIT OR Apache-2.0
- windows-result@0.4.1: MIT OR Apache-2.0
- windows-strings@0.5.1: MIT OR Apache-2.0
- windows-sys@0.59.0: MIT OR Apache-2.0
- windows-sys@0.61.2: MIT OR Apache-2.0
- windows-targets@0.52.6: MIT OR Apache-2.0
- windows-threading@0.2.1: MIT OR Apache-2.0
- wnaf@0.14.1: Apache-2.0 OR MIT
- x25519-dalek@3.0.0: BSD-3-Clause
- x509-cert@0.3.1: Apache-2.0 OR MIT
- yasna@0.6.0: MIT OR Apache-2.0
- zerocopy@0.8.66: BSD-2-Clause OR Apache-2.0 OR MIT
- zeroize@1.9.2: Apache-2.0 OR MIT
- zeroize_derive@1.5.0: Apache-2.0 OR MIT
- zip@9.8.2: MIT
- zlib-rs@0.6.9: Zlib
- zmij@1.0.23: MIT
- zopfli@0.8.4: Apache-2.0

## 4. The web apps (bundled into web/dist by the build)

- react 18.3.1, react-dom 18.3.1 and scheduler 0.23.2: MIT, Copyright (c) Facebook, Inc. and its affiliates.
- qrcode 1.5.4: MIT, Copyright (c) 2012 Ryan Day. dijkstrajs 1.0.3: MIT (adapted from the Dijkstar project).

Permission is hereby granted, free of charge, to any person obtaining a copy of this software and associated documentation files (the "Software"), to deal in the Software without restriction, including without limitation the rights to use, copy, modify, merge, publish, distribute, sublicense, and/or sell copies of the Software, and to permit persons to whom the Software is furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.
