# Security

## Reporting a problem

Please report a security problem privately, with GitHub's "Report a vulnerability" button on the repository's Security tab
(private vulnerability reporting). Do not open a public issue for it. You will get an answer as soon as the maintainer can
give one; this is a small project, so please be patient.

## What Wedgeless protects, and what it does not

Wedgeless is meant for a band's own WiFi, not the internet. Do not expose its ports to the internet.

- **Band password.** A phone must give the band password to join. It is saved in `state.json` in clear (it is read out to the
  band) and the engineer can change it on the desk. Wrong passwords and PINs count toward a per-address lockout.
- **PINs and roles.** The engineer and leader roles use PINs that are stored as PBKDF2 hashes. A phone gains only the powers of
  its role; the contract (docs/contracts/CORE-API.md) says what each role may do, including the stage lock.
- **Two doors.** HTTPS on 8843 (a certificate from the server's own CA, which a phone must trust, or your own certificate) and
  plain HTTP on 8842 for phones that do not trust the CA. The HTTP door is not encrypted: use it on a WiFi you trust.
- **Hearing safety.** Limiter ceilings, safe start, fade-in and "Fade all ears" are safety features. A bug that makes an ear
  louder than it should be is a security-grade bug here: report it the same way.
- **Files.** The engine writes your song library, the data folder and, if you use the desk's Inputs page, `FlexASIO.toml`.

## Supported versions

Only the latest release is supported.
