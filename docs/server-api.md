# Server API reference

Public routes registered in `server/src/lib.rs` and `server/src/routes/mod.rs`.
Paths are relative to the server origin; `{id}` and `{user_id}` are path parameters.
Bearer **Yes** means `Authorization: Bearer <session token>` is required.
Parent-only operations also require the caller's parent role in the family.
The separate local admin listener is described in [server/README.md](../server/README.md#admin-api-local).

## Health and info

| Path | Methods | Bearer | Purpose |
|---|---|---|---|
| `/health` | GET | No | Return service health and version. |
| `/server/info` | GET | No | Return server identity, name, and advertised public URLs for onboarding. |

## Auth

| Path | Methods | Bearer | Purpose |
|---|---|---|---|
| `/auth/register` | POST | No | Create an email/password account and issue a session. |
| `/auth/login` | POST | No | Exchange email/password credentials for a session. |
| `/auth/device/signup` | POST | No | Create a passwordless account with a device public key and issue a session. |
| `/auth/device/session` | POST | No | Verify a device signature and issue a session. |
| `/devices` | POST | Yes | Register a device public key for the signed-in account. |
| `/me` | GET, DELETE | Yes | Read account, family, and children; or delete the caller's account and revoke access. |

## Family and sharing

| Path | Methods | Bearer | Purpose |
|---|---|---|---|
| `/families` | POST | Yes | Create a family and its first child. |
| `/families/join` | POST | Yes | Join a family using its invite code. |
| `/families/leave` | POST | Yes | Leave the caller's family without deleting its remaining members' data. |
| `/families/pairing-tokens` | POST | Yes | Mint a single-use five-minute proximity pairing token (parent only). |
| `/families/pair` | POST | Yes | Join a family by consuming a pairing token. |
| `/families/invite/rotate` | POST | Yes | Replace the family's invite code (parent only). |
| `/families/members` | GET | Yes | List family members, roles, access expiry, and last-seen information. |
| `/families/members/{user_id}` | DELETE | Yes | Remove a member and revoke their access (parent only). |
| `/families/invites` | GET, POST | Yes | List pending invites or create an expiring single-use invite (parent only). |
| `/families/invites/{id}` | DELETE | Yes | Revoke a pending invite (parent only). |
| `/invites/redeem` | POST | Optional | Redeem an invite secret, creating a device-key account or reusing the authenticated account with no family. |

## Children

| Path | Methods | Bearer | Purpose |
|---|---|---|---|
| `/children` | GET, POST | Yes | List the family's children or create a child. |

## Events

| Path | Methods | Bearer | Purpose |
|---|---|---|---|
| `/events` | GET, POST | Yes | List family events (optionally by child or change-feed cursor) or log an event. |
| `/events/{id}` | PATCH, DELETE | Yes | Update an event or soft-delete it, retaining a change-feed tombstone. |

## Timers

| Path | Methods | Bearer | Purpose |
|---|---|---|---|
| `/timers` | GET, POST | Yes | List active timers or start a timer for a child. |
| `/timers/{id}` | PATCH | Yes | Adjust an active timer's start time. |
| `/timers/{id}/pause` | POST | Yes | Pause a running timer. |
| `/timers/{id}/resume` | POST | Yes | Resume a paused timer. |
| `/timers/{id}/stop` | POST | Yes | Stop a timer and create the matching sleep or breastfeeding event when applicable. |

## State and timeline

| Path | Methods | Bearer | Purpose |
|---|---|---|---|
| `/state` | GET | Yes | Return a child's current state, recent activity, and active timer. |
| `/timeline` | GET | Yes | List family or child events, including change-feed support through `since`. |

## Export

| Path | Methods | Bearer | Purpose |
|---|---|---|---|
| `/export` | GET | Yes | Download the family's JSON data bundle. |
| `/export.csv` | GET | Yes | Download the family's event history as CSV. |

## Summary

| Path | Methods | Bearer | Purpose |
|---|---|---|---|
| `/summary/daily` | GET | Yes | Summarize a child's feeds, sleep, diapers, and other events for a day or explicit time window. |

## Live Activity

| Path | Methods | Bearer | Purpose |
|---|---|---|---|
| `/live-activity/tokens` | POST, DELETE | Yes | Register an ActivityKit update token or remove tokens; both methods require `X-Client-Id`. |

## Sync

| Path | Methods | Bearer | Purpose |
|---|---|---|---|
| `/sync` | GET (WebSocket upgrade) | Session required, not a bearer header | Stream live family-scoped updates; authenticate using `?token=` or the first WebSocket auth message. |

Sync requires family membership. Without `?token=`, send
`{"type":"auth","payload":{"token":"<session>","client_id":"<stable-id>"}}`
within 15 seconds. See the [WebSocket protocol](../server/README.md#websocket-sync-protocol)
for envelopes and messages; sync is live-only, so use the events change feed to catch up.
