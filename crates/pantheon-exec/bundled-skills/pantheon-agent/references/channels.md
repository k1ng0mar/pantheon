# Channels

- The gateway is one HTTP listener, dashboard control plane plus
  AG-UI, auth by `X-Pantheon-Token` or Bearer. Start it with
  `pantheon serve`.
- Telegram is live polled, Discord inbound is live via the gateway
  websocket, outbound for both is REST. Channel tokens live in
  `gateway.env`. Set them with /secrets, BotToken scope, which
  mirrors the token into `gateway.env` where /send reads it.
- `/send telegram <text>` and `/send discord <text>` send a message.
  A send also needs a delivery target, such as a chat id, set
  separately from the token.
- `/gateway` shows gateway status in the TUI.
- The gateway has no channel tokens by default, so it is idle until
  a token is set. That is a legitimate configuration, not a failure.
