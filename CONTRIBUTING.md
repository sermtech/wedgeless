# Contributing to Wedgeless

Thanks for wanting to help. Wedgeless is early software that people may use on stage, so changes are reviewed carefully.

## Before you start

- Open an issue first for anything bigger than a small fix, so the work is not wasted.
- Read [AGENTS.md](AGENTS.md): the contracts in `docs/contracts/` are binding (change the contract first, then the code; every
  fixture must keep passing), and some code is risk code (hearing safety, the house output, the live transport, auth and
  message checks, file writes). Changes there need a test for each failure mode and a careful review.
- Build and test with [docs/BUILDING.md](docs/BUILDING.md). Run the tests of the part you changed before you open a pull request.

## Licensing of contributions

Wedgeless is released under AGPL-3.0, and its copyright holder also offers it under other (commercial) terms. So that both can
stay true, every contribution needs this agreement:

> By submitting a pull request, patch or other contribution, I confirm that I wrote it (or have the right to submit it), that I
> license it to the project under the GNU Affero General Public License v3.0, and that I grant the copyright holder a
> perpetual, worldwide, non-exclusive, royalty-free, irrevocable license to use, modify, sublicense and distribute it under
> any other terms as well, including commercial licenses.

Sign off each commit (`git commit -s`) to confirm it. If you cannot agree to this, please do not send code; an issue
describing the problem or the idea is just as welcome.

## Pull requests

- Keep a change small and in the style around it; reuse what is there.
- Add or update tests that check behavior through the public entry point (a message, a function, a page), not internals.
- Say what you ran. If a test fails on your machine and you think it is flaky, say which one and why.
- Do not commit machine paths, passwords, certificates or real people's names.

## Conduct

Be kind and be specific. Disagree with ideas, not people.
