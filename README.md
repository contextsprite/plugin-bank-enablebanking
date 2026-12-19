# Bank accounts, a ContextSprite plugin

Brings in the transactions, booked and reserved, and the balances of a person's bank
accounts, read-only, through [Enable Banking](https://enablebanking.com),
a licensed account-information service that is free for one's own
accounts. Transactions come in as `transaction` items (day, amount with
money out as negative, currency, counterparty, description, bank,
account) and balances as `balance` items, so they can be searched, asked
about in SQL, and used by workflows. It also offers two tools, `refresh`
and `status`.

## What it needs

An Enable Banking application of your own: sign in at enablebanking.com,
add a Production application with a key generated in the browser, and
link your accounts to it there. The plugin is given the application's id,
the key file's text, and the bank connections Enable Banking made.

Connecting a bank from the Sprite app is not built yet: the box cannot
yet receive the answer a bank sends back after you approve. Until it is,
the connections are moved in from another program that made them.

## How it behaves

- Each request is signed inside the plugin with the application's key.
  The key is kept on the box, encrypted with the person's key.
- Banks may allow only four reads a day while the person is not there, so
  it reads three times a day (05:00, 11:00 and 17:00 UTC), and `refresh`
  counts against the same four.
- Each read asks again for the last few days, since a payment a bank had
  only reserved is booked later under the earlier day.
- A payment the bank has only reserved is not a `transaction` yet: its
  reference and amount can still change. It is brought in as a
  `reserved_transaction`, a kind that holds what is reserved now: once the
  bank books it or lets it go, it is gone from there, so nothing is
  counted twice.
- A transaction is known by its account and the bank's own reference, so
  asking again never makes a second copy.

    cargo test          # signing, and reading what the service answers
    rustup target add wasm32-wasip2
    ./build.sh          # out/bank-enablebanking.wasm, out/bank-enablebanking.json

A plugin is a WebAssembly component plus a manifest. The box runs it in a
sandbox: it reaches only the servers its manifest names, through the box.
The interface it is built against is in `wit/host.wit`, copied from
[contextsprite/hub](https://github.com/contextsprite/hub).

A tag `vX.Y.Z` matching the manifest's version makes a release with both
files and their checksums.
