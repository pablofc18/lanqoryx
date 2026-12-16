# Security policy

## Reporting a vulnerability

Please report security problems privately, not in a public issue. Use GitHub's
private vulnerability reporting: on the repository page, open the **Security**
tab and choose **Report a vulnerability**.

Include what you found, the version (`lanqoryx --version`) and how to
reproduce it. You can expect an answer within a week. Fixes go into the next
release, and the report is credited unless you prefer otherwise.

## Scope

lanqoryx is a home-network monitor with no authentication on its dashboard and
API, by design: keep the `listen` address on `127.0.0.1` or behind a firewall
(see [docs/api.md](docs/api.md)). Reaching it from an untrusted network is a
configuration problem, not a vulnerability. Flaws in how it parses network
traffic, handles files, or exposes data beyond what the documentation says are
in scope.

## Supported versions

Only the latest release receives fixes.
