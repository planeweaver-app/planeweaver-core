[English](README.md) · Español · [中文](README.zh-CN.md)

# planeweaver-core

El núcleo compartido en Rust de [Planeweaver](https://github.com/planeweaver-app/planeweaver-core):
el modelo de dominio, la lista de dibujo, el renderizador wgpu, el almacén
local y la frontera de extensiones. El cliente de escritorio, el cliente
WebAssembly del servidor y los compañeros móviles se construyen sobre estos
crates.

| Crate | Qué es |
|---|---|
| `planeweaver-core` | documentos de mapa, niebla de guerra, proyección, fichas, relojes y reglas de fusión. Sin interfaz, sin E/S, sin GPU. |
| `planeweaver-viewer` | documento + cámara → una lista de dibujo independiente del backend |
| `planeweaver-render` | el ejecutor wgpu de una lista de dibujo |
| `planeweaver-store` | persistencia local: notas, documentos, recursos direccionados por contenido |
| `planeweaver-legacy` | importador unidireccional de los datos de Dungeon Revealer Desktop |
| `planeweaver-api` | tipos de cable versionados, compartidos con el servidor |
| `planeweaver-backend-client` | el motor de sincronización que funciona sin conexión |
| `planeweaver-extension-sdk` | el SDK de invitado para WebAssembly |
| `planeweaver-extension-api` | la API de extensiones del anfitrión |
| `planeweaver-extension-host` | el cargador y supervisor de extensiones |

Los nombres de paquete son `planeweaver-*`; los nombres de biblioteca son
`pw_*`, así que los crates se usan como `pw_core`, `pw_viewer` y demás.

## Compilación

Rust estable, sin GPU para los crates portables:

```sh
cargo test --workspace
cargo check -p planeweaver-core -p planeweaver-viewer \
    -p planeweaver-api -p planeweaver-extension-sdk --target wasm32-unknown-unknown
```

Las pruebas de GPU de `planeweaver-render` están marcadas con `#[ignore]`;
necesitan un dispositivo.

## Licencia

AGPL-3.0-or-later, salvo `planeweaver-extension-sdk`, que es Apache-2.0 para
que enlazar una extensión de terceros no la obligue al copyleft. Véase
[`docs/licensing.md`](docs/licensing.md).

Los gráficos son CC BY 4.0; el nombre y el icono se rigen por una
[política de marcas](https://github.com/planeweaver-app/.github/blob/main/TRADEMARK.md).
