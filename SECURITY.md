# Security policy

## Reporting a vulnerability

Please report security problems privately through GitHub:
**[Report a vulnerability](https://github.com/Bluetwinklez/lantern-word/security/advisories/new)**
(Security tab › Advisories › Report a vulnerability).

Don't open a public issue or pull request for a vulnerability until a fix is released.

Useful to include:
- the Lantern Word version or commit, and the platform (macOS, Windows, Linux, BSD, web);
- what an attacker can do, and what they need (a crafted document, MCP or control-channel access, a local account…);
- steps or a sample file that reproduce it.

We'll acknowledge the report, keep you updated while we work on a fix, and credit you in the advisory unless you'd rather not be named.

## Supported versions

Fixes go into `main` and ship in the next release. Older releases don't get backported fixes.

## Scope

In scope: anything that lets a document, file, command, MCP or control-channel request, or network response read or write files it shouldn't, run code, leak data, or crash Lantern Word and lose the user's work.

Crashes from hostile input count, because Lantern Word treats every panic as a bug (see [docs/architecture.md](docs/architecture.md)).

## Network paths

Lantern Word makes no network request unless you turn the feature on. Every outbound path:

- **Update check**: off by default; Help > Check for Updates asks, or Options turns the start-up check on.
- **WebDAV save and open**: only to the HTTPS address you type; redirects are not followed. A private or loopback host is logged as a warning.
- **Translation endpoint**: only to the HTTPS address you type, when enabled; same rules as WebDAV.
- **Language packs**: only when you install one from Options > Language.
- **Control channel (`--control`)**: off by default; listens on 127.0.0.1 and needs the token. It reads and writes any path your account can, so keep the token file private.

Fields that name a file or a share (`INCLUDETEXT`, `INCLUDEPICTURE`, `LINK`, `DDE`) and external
relationships in a document are never fetched.
