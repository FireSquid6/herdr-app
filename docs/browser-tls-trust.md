# Browser TLS trust decision (#11)

**Keep default denial.** With [actionable certificate errors](browser-tls-acceptance.md)
in trusted browser chrome, no workflow has been demonstrated that needs
an exception inside Herdr. There is no bypass button, switch, Herdr CA,
credential import or saved exception list. Herdr denies certificate errors in
CEF and suppresses Chromium's interstitial pixels and page input, keeping only
trusted browser controls available. Old Chromium exceptions are cleared when
CEF initializes each Herdr profile. This does not change host trust.

First fix the server certificate: it must be current, match the address and
chain to a trusted issuer. If you control a development certificate and verify
its identity, explicitly configure trust through the environment that runs CEF.
Herdr does not change that environment's trust or limit its scope. For paired
and opted-in SSH panes, `localhost` belongs to the destination, but TLS
validation runs in an isolated local CEF worker. The destination trust store
is not forwarded. The viewer never retries over a direct connection. Profiles remain
temporary per tab. Plain HTTP loopback is unchanged.

Revisit only for a documented workflow that cannot use normal trust, and only
if CEF can enforce explicit local consent for the specific workspace, host,
port and certificate. A changed certificate must require fresh consent; any
exception must be inspectable and revocable, with its lifetime documented.
Verify approval, denial, revocation, certificate changes and workspace isolation
with owned fixtures before shipping. Worker exceptions are out of scope.
