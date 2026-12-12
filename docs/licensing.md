# Licensing

Planeweaver's core is **AGPL-3.0-or-later** with one deliberate exception.

| Crate | Licence | Why |
|---|---|---|
| `planeweaver-extension-sdk` | Apache-2.0 | It is statically linked into every third-party guest `.wasm`. Under AGPL, every extension author would inherit copyleft from the SDK. Apache-2.0 keeps the ABI free to use and carries a patent grant. |
| every other crate here | AGPL-3.0-or-later | The network-use copyleft is the point of the project's licence choice. |

Apache-2.0 is one-way compatible with AGPL-3.0: the host may depend on the
SDK, and the combined product stays AGPL-3.0-or-later. The full texts are
[`LICENSE`](../LICENSE) and
[`crates/pw-extension-sdk/LICENSE`](../crates/pw-extension-sdk/LICENSE).

The extensions repository is Apache-2.0 as a whole: it contains example code
and the catalogue that third parties copy. A third-party extension keeps
whatever licence its author declares, and the catalogue names it.

The artwork is CC BY 4.0; the product name and icon are not covered by either
licence and are governed by the
[trademark policy](https://github.com/planeweaver-app/.github/blob/main/TRADEMARK.md).

If you run a modified Planeweaver as a network service, AGPL-3.0 section 13
requires you to offer the Corresponding Source of the version you run to the
people using it.
