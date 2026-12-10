# Changelog

## 0.5.0 - 2026-12-09

### Changes

- Pastes can be 10x bigger now. The server stores up to 2 MB of encrypted data, and the editor allows about 1.25 MB. Workspaces went up by the same amount.
- Fixed mobile scrolling. Markdown no longer runs off the side of the screen. Wide tables and code blocks scroll sideways, and the footer doesn't hide behind the browser bar anymore.
- Long dialogs scroll on small screens.
- Typing in big pastes is much faster. Highlighting only reruns when the text changes. Pastes over 20 KB get highlighted once you stop typing, and editable pastes over 100 KB skip highlighting while you edit. Read-only pastes are still highlighted.
- Language detection only looks at the start of a paste, so huge pastes don't lock up the page.
- Fixed saving large pastes, which used to fail in the browser.

### Security

Claude with Defense access was used to comb over and improve security on the project.

- The admin dashboard stays off unless `ADMIN_SECRET` is at least 16 characters. Before, an empty `ADMIN_SECRET` (the docker-compose default) let anyone log in with a blank password.
- Logging out of the admin dashboard now actually ends the session. Sessions also end when the server restarts.
- A burn-after-read paste can no longer be read twice by opening the link at the same time.
- Fixed a possible XSS in the code highlighter's fallback.
- The server now sends security headers (CSP, frame blocking, no-referrer) on every response, and API responses aren't cached. The CSP in `site/public/_headers` is stricter too.
- Stricter input checks on request size, paste IDs, the language field and expiration times.
- The paste endpoints can't read or change workspaces anymore, and vice versa.
- Expired pastes are cleaned up every 5 minutes, and deleted data is overwritten on disk.
- Admin pages are rate limited now. A new `CLIENT_IP_HEADER` setting makes rate limits work per visitor behind a reverse proxy.
- The Docker container runs read-only with no extra privileges.
- In production, localhost is no longer an allowed CORS origin by default.

### Heads up

- `ADMIN_SECRET` must be at least 16 characters, or the dashboard stays off.
- Admins get logged out whenever the server restarts.
- API clients that send a language name longer than 32 characters get a 400.
