# `receipt` block contract (v1)

Model-authored card for a bill or receipt: the model lists the items, the **card does the arithmetic**
(subtotal, tax, tip, total, split per person), and the user can change the tip and the number of people on
the card. No native command emits it. Listed in [../README.md](../README.md) ("Registered fences").
Platforms: iOS, Android. `maxBytes` 8192.

The body is **untrusted**. Top-level strictness, `v`, "Dropping", text trimming and cutting follow the
[track contract](../track/README.md) ("Parsing rules").

```json
{"title":"Dinner at Pujol","currency":"MXN","items":[{"name":"Tasting menu","qty":2,"price":2850},
 {"name":"Wine pairing","price":1900},{"name":"Birthday discount","price":-500}],
 "tax_percent":16,"tax_included":true,"tip_percent":15,"split":3}
```

## Parsing rules

| Field | Type | Rules |
|---|---|---|
| `title` | string | Optional. Trimmed, empty → absent, cut to 80 |
| `currency` | string | Optional. Exactly 3 ASCII uppercase letters (no trimming), else absent |
| `items` | array | **Required** array, else block invalid. Non-objects dropped; each item validated; then the first 30 kept. At least one item, else block invalid |
| `items[].name` | string | **Required**: trimmed, non-empty, cut to 60; else the item is dropped |
| `items[].price` | number | **Required** unit price, a JSON number (not a boolean) with `|price| < 1e7`; negative is allowed (a discount); else the item is dropped |
| `items[].qty` | number | Optional, default 1. Present: a JSON number with `0 < qty ≤ 1000`; anything else drops the item |
| `tax_percent` | number | Optional. A JSON number in `[0, 100]`; else absent (no tax row) |
| `tax_included` | bool | Optional. A JSON boolean; anything else → `false` |
| `tip_percent` | number | Optional initial tip. A JSON number in `[0, 100]`; else 0 |
| `split` | number | Optional initial number of people. A JSON number equal to an integer in `[1, 20]`; else 1 |

## Arithmetic (integers only)

Every amount is an integer count of **minor units**. `d` = 0 for `JPY KRW CLP VND ISK UGX PYG XOF XAF`,
else 2 (also with no currency).

**Scaling.** `scaled(x, k)` takes the shortest round-trip decimal form of the double `x` and rounds it
half-even to `k` fraction digits, as an integer count of `10^-k` (`scaled(2.675, 2)` = 268, from the
decimal `2.675`). Then:

- `price_minor = scaled(price, d)`, `qty_milli = scaled(qty, 3)`, percents in hundredths: `p_h = scaled(p, 2)`.
- `line = div(qty_milli × price_minor, 1000)` where `div(a, b)` is `a / b` rounded half-even (`b > 0`, `a` may be negative).
- `subtotal = Σ line`; `base = max(subtotal, 0)`.
- Tax (only with `tax_percent`): not included → `tax = div(base × tax_h, 10000)`, added to the total;
  included → `tax = div(base × tax_h, 10000 + tax_h)`, shown but **not** added.
- `tip = div(base × tip_h, 10000)`.
- `total = subtotal + (tax when not included) + tip`; `each = div(total, split)` (shown when `split > 1`).

The ranges above keep every product below 2^63.

## Card

- Inline (fixed height from the parsed block): receipt icon and `title` (else "Receipt"); up to 5 item rows
  (`name`, `× qty` when qty ≠ 1, line amount) and "All items (N)" when there are more; Subtotal; Tax
  ("Tax (16%)" or "Tax included (16%)"); a Tip row with choices 0, 10, 15, 18, 20 % plus the initial tip
  when it is not one of them (sorted); Total; People − / + (1–20) and "Each" when more than one.
- Amounts are shown with the device locale's number format and `d` fraction digits, with the currency
  when present. Percents show up to two decimals without trailing zeros (`16%`, `8.25%`).
- Tip and people are per card instance (not saved, not sent to the model). Tapping "All items" opens the full
  screen with every item and the same summary and controls.
- No actions, no commands.

## Fixtures (`fixtures/`, tested on iOS and Android)

`cases.json`: `{"cases":[{"name", "body", "expect"}]}`. `expect` null = code block; otherwise `title`,
`currency` (null = absent), `decimals`, `items` (`[name, qty_milli, price_minor, line]`), `tax_h` (null = no
tax), `tax_included`, `tip_h`, `split`, `subtotal`, `tax`, `tip`, `total`, `each`, and `adjust`: a list of
`[tip_h, split, tip, total, each]` after the user picks that tip and people count.
`div_cases.json`: `[a, b, div(a, b)]`. `scaled_cases.json`: `[x, k, scaled(x, k)]`.
