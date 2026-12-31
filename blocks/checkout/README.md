# `checkout` block contract (v1)

Model-authored "ready to pay" card: the agent filled a shop's cart, and the person pays on the shop's own
page in the in-app browser. The card shows what is in the cart and opens that page. It takes no payment and
holds no card details. No native command emits it. Listed in [../README.md](../README.md)
("Registered fences"). Platforms: iOS, Android.

`maxBytes` is 4096 UTF-8 bytes of the body; exactly 4096 is accepted. The block is invalid only when the top
level is not usable (as in the track contract) or `url` is invalid; nothing else makes it invalid.

The body is **untrusted**. Top-level strictness, `v`, "Dropping", text trimming and cutting follow the
[track contract](../track/README.md) ("Parsing rules").

```json
{"url":"https://shop.example.com/checkout","title":"Coffee order",
 "items":[{"name":"Espresso beans 12 oz","qty":2,"price":22}],
 "total":51.5,"currency":"USD","note":"Includes $7.50 shipping"}
```

## Parsing rules

| Field | Type | Rules |
|---|---|---|
| `url` | string | **Required**. See "URL"; missing or invalid → block invalid |
| `title` | string | Optional. Trimmed, empty → absent, cut to 80 |
| `currency` | string | Optional. As in [receipt](../receipt/README.md): exactly 3 ASCII uppercase letters (no trimming), else absent |
| `items` | array | Optional. Not an array → no items. Each element uses the receipt item rules (`name`, `price`, `qty`); non-objects and invalid items are dropped; then the first 10 are kept. Zero items is valid |
| `total` | number | Optional. A JSON number (not a boolean) with `0 ≤ total < 1e9`; anything else → absent |
| `note` | string | Optional. Trimmed, empty → absent, cut to 120 |

**URL.** The track "Source URL" rules, with two more: the scheme must be `https` (case-insensitive), and
`host` must not be an own host. `host` is the authority without any `:port`, lowercased. An own host equals
`senko.computer` or `usesenko.com`, or ends with `.senko.computer` or `.usesenko.com`. The URL is trimmed
first (as the track "Source URL" rules do), and otherwise kept as written.

## Arithmetic (integers only)

Amounts are integer counts of minor units. `d` (fraction digits), `scaled`, `div` and the item line are as
in [receipt](../receipt/README.md) ("Arithmetic"):

- `price_minor = scaled(price, d)`, `qty_milli = scaled(qty, 3)`, `line = div(qty_milli × price_minor, 1000)`.
- `total_minor = scaled(total, d)`.

The total is the one the body states. It is never computed from the items, so it can include shipping,
tax or discounts that no item shows.

## Card

- Fixed height from the parsed block: bag icon and `title` (else "Ready to pay"); shop line with `host`;
  up to 3 item rows (receipt row format: `name`, `× qty` when qty ≠ 1, line amount), then "and N more",
  where N is the number of kept items (after the cap of 10) minus 3, shown only when N > 0;
  `note`; a Total row (`total_minor` formatted as in receipt, or "Total shown at checkout"); the line
  "You pay the shop directly. Senko never sees your card."; and one button, "Pay in browser".
- The shop line is always `host`; no body field is ever shown as the seller.
- The button runs `openInBrowser(url)` ([../README.md](../README.md), "Card actions").
- No full-screen view, no state, no commands.

## Fixtures (`fixtures/`, tested on iOS and Android)

`cases.json`: `{"cases":[{"name", "body", "expect"}]}`. `expect` null = code block; otherwise `url` (as
written), `host`, `title`, `currency`, `decimals`, `items` (`[name, qty_milli, price_minor, line]`),
`total_minor` and `note`. `title`, `currency`, `total_minor` and `note` are null when absent.
