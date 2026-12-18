# Popup authentication compatibility

This is local Linux CEF behavior, not a provider compatibility promise. Run the
[private popup acceptance setup](browser-popups-acceptance.md) first. Use
`python3 tests/fixtures/browser-popups/serve.py` for the auth cases and open
`/auth.html` at the loopback origin it prints. Do not use real credentials,
accounts, or payments.

| Flow | Local behavior / owned check |
| --- | --- |
| Activated popup with an opener | A script-created window stays in the source pane and profile. `/index.html` checks origin- and WindowProxy-validated `postMessage`, then `window.close()` and `WindowProxy.closed`. |
| Foreground new-window link | Opens as a tab. Chromium's implicit `noopener` for `target="_blank"` still applies. |
| Activated `about:blank` then navigate | **Open blank then start auth** writes an owned placeholder into the real popup. Follow its link to the auth callback; the same popup keeps its opener. |
| HTTP redirects and cookie handoff | **Start simulated auth redirect** follows two HTTP redirects, one of which sets an HttpOnly fixture cookie. Verify the callback's final URL and `opener=true cookie=shared`. |
| Result and close during a redirect-based flow | **Return simulated result and close** removes the callback tab, selects the opener, and reports `owned-auth-result cookie=shared` there. The opener fetches the cookie state separately; it is not accepted from the message payload. |
| Isolation | **Check workspace cookie** reports `cookie=isolated` in a different workspace or in a separate ephemeral browser pane at the same fixture URL. |
| Unsolicited windows and external schemes | Blocked. Popups cannot escape through `file:`, external app protocols, or a non-web redirect. No unsupported URL is interpreted as search text. |
| Reverse opener access, COOP, COEP, third-party cookie rules | Chromium's normal restrictions apply. The app does not restore a severed opener, substitute for cookies blocked by Chromium, or change origin policy. Provider behavior is unverified. |
| Paired/SSH popup and shared remote sign-in | Not supported by this feature; in-page requests do not open on the viewer. Paired workers use temporary per-tab profiles. Remote profile sharing requires a separate ownership decision. |
| OAuth/payment providers, native-app handoff, credentials | No real-provider validation; no claim of universal OAuth or payment compatibility. Native protocol handoff is blocked. |

Run the redirect case with a background tab already open so that restoring the
opener on close is distinguishable from simply picking the adjacent tab. Check
that the opener's original `browser_id` survives. Run the blank case separately
before loading the cookie probes in fresh workspaces. Switching tabs preserves
live CEF state; restarting Herdr does not restore a live opener relationship.

## Recorded checks

In the [private ADM run](browser-popups-acceptance.md#recorded-checks), the
callback committed `/auth-finish.html` after both HTTP redirects and reported
`opener=true cookie=shared`. Closing it selected the same native opener while
another tab remained open. The opener independently reported
`owned-auth-result cookie=shared`. The live blank popup painted its link and
kept the same native ID after navigation to the callback. A fresh workspace and
an ephemeral pane in the original workspace each reported `cookie=isolated`;
after its own redirect flow, the ephemeral pane's popup read its newly set
fixture cookie.
Screenshots confirmed the explicit light background and readable text in the
blank popup and at the callback. No real-provider testing was performed.
