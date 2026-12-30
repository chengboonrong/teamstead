# Third-party notices

Teamstead is licensed under [AGPL-3.0-only](LICENSE). The following source files
and assets include material from other projects. The links below give the upstream
versions and the full licence texts and copyright notices for that material.
The binary and the container image also include the libraries under
[Linked libraries](#linked-libraries).

## Form parsing

[Starlette 1.10.0](https://github.com/Kludex/starlette/tree/1.10.0/starlette)
([BSD-3-Clause](LICENSES/Starlette.md))

- `rust/app/src/browser/form.rs` adapts the form dispatch in `requests.py` and
  the limits in `formparsers.py` to buffered Rust requests.
- `rust/app/src/pycompat/multipart.rs` ports the `MultiPartParser` callbacks
  from `formparsers.py` to Rust and keeps uploaded files in memory.

[python-multipart 0.0.34](https://github.com/Kludex/python-multipart/blob/0.0.34/python_multipart/multipart.py)
([Apache-2.0](LICENSES/python-multipart.txt))

`rust/app/src/pycompat/multipart.rs` translates the multipart state machine and
header parsing to Rust. It processes the entire request body in one write.

[CPython 3.14.2](https://github.com/python/cpython/blob/v3.14.2/Lib/email/message.py#L73-L96)
([PSF-2.0](LICENSES/CPython-3.14.2.txt))

`rust/app/src/pycompat/multipart.rs` translates python-multipart's adaptation of
`email.message._parseparam`. It splits quoted header parameters on Latin-1
bytes and trims spaces and tabs. Copyright (C) 2001 Python Software Foundation.

## Admin imports

[CPython 3.12.11](https://github.com/python/cpython/tree/v3.12.11)
([PSF-2.0](LICENSES/CPython-3.12.11.txt))

- `rust/app/src/admin/csv_import.rs` ports the reader in `Modules/_csv.c` and
  `DictReader` in `Lib/csv.py` to Rust. It supports the Excel dialect used for
  opening balances and validates each row.
- `rust/app/src/admin/zipfile.rs` ports the reader in `Lib/zipfile/__init__.py`
  to Rust. It reads stored and deflated entries from an in-memory archive.
- `rust/app/src/admin/decimal.rs` adapts
  [`_decimal.c`](https://github.com/python/cpython/blob/v3.12.11/Modules/_decimal/_decimal.c)
  ([BSD-2-Clause](LICENSES/CPython-decimal.txt)). It converts Unicode decimal
  digits to ASCII and handles whitespace and underscores in Rust.
- The `public` check in `rust/app/src/oauth/urls.rs` expresses the special-purpose
  address ranges of `Lib/ipaddress.py` as Rust match patterns, and adds the
  RFC 6598 shared address space.

[libmpdec 2.5.1 bundled with CPython 3.12.11](https://github.com/python/cpython/tree/v3.12.11/Modules/_decimal/libmpdec)
([BSD-2-Clause](LICENSES/libmpdec.txt))

`rust/app/src/admin/decimal.rs` adapts the number scanner in `io.c` and exponent
checks in `mpdecimal.c` to Rust. It uses a vector of digits for half-day validation.

## Unicode data

[Unicode Character Database 15.0.0](https://www.unicode.org/versions/Unicode15.0.0/)
([Unicode-DFS-2016](LICENSES/Unicode.txt)). © 2022 Unicode®, Inc.

`rust/app/src/pycompat/tests/unicode_tables.py` uses CPython's character data
and string operations to generate `rust/app/src/pycompat/tables.rs`. It stores
decimal zeroes, printability, case properties and case mappings as Rust ranges
and expansion tables.

## Migration template

[Alembic 1.20.1](https://github.com/sqlalchemy/alembic/blob/rel_1_20_1/alembic/templates/generic/script.py.mako)
([MIT](LICENSES/Alembic.txt))

`migrations/script.py.mako` retains the generic template's revision metadata
and upgrade and downgrade placeholders. It simplifies imports and removes
the type annotations on revision identifiers.

## Chat cards

`rust/app/src/mcp/card.html` is built from `rust/app/card` and includes
[A2UI](https://github.com/a2ui-project/a2ui) (Apache-2.0),
[Lit](https://lit.dev/) (BSD-3-Clause), [Zod](https://zod.dev/) (MIT) and smaller
npm packages. [LICENSES/card.txt](LICENSES/card.txt) lists each package with its
version, copyright notice and licence.

## Architecture diagram

[stack-diagram v0.10.0](https://github.com/caru-ini/stack-diagram/tree/v0.10.0/skills/stack-diagram/assets)
([MIT](LICENSES/stack-diagram.txt))

`docs/architecture.html` uses the HTML and CSS template.
Teamstead supplies the system layout, labels and connections.

## Landing page fonts

- `site/fonts/` holds the latin subsets of Funnel Display and Funnel Sans, as served by Google Fonts.
  Copyright 2024 The Funnel Project Authors (https://github.com/Dicotype/Funnel). They are under the
  SIL Open Font License 1.1 ([site/fonts/OFL.txt](site/fonts/OFL.txt)).

## Chat app icons

`site/connect.js` uses the [OpenAI](https://github.com/simple-icons/simple-icons/blob/13.21.0/icons/openai.svg)
and [Claude](https://github.com/simple-icons/simple-icons/blob/13.21.0/icons/claude.svg)
paths from Simple Icons 13.21.0 ([CC0 1.0](https://github.com/simple-icons/simple-icons/blob/13.21.0/LICENSE.md)).
The marks are trademarks of OpenAI and Anthropic. Teamstead uses them only to name
their apps and is not endorsed by either company.

## Linked libraries

The `teamstead` binary statically links Rust crates, the Rust standard library
and musl libc. The release archives include these notices next to this file,
and the container image has them under `/licenses`:

- `CRATE_LICENSES.txt` gives the licence text for every crate that the binary is
  built from.
  The image build generates it from `rust/app/Cargo.lock` with
  [cargo-about](https://github.com/EmbarkStudios/cargo-about), and fails on a
  licence that `rust/about.toml` does not accept.
- `RUST_LIBRARY_LICENSES.html` is the Rust toolchain's copyright notice for the
  standard library.
- [musl libc 1.2.5](https://musl.libc.org/) ([MIT](LICENSES/musl-1.2.5.txt)) is
  the C library that the Rust toolchain bundles for its musl targets.

The container image also contains the Mozilla CA certificate bundle at
`/etc/ssl/certs/ca-certificates.crt`, unmodified from Alpine Linux's
[ca-certificates-bundle](https://pkgs.alpinelinux.org/package/v3.24/main/x86_64/ca-certificates-bundle)
package. The certificate data is under
[MPL-2.0](https://www.mozilla.org/en-US/MPL/2.0/), and the package page links to
its source.
