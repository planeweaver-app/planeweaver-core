[English](README.md) · Español · [中文](README.zh-CN.md)

# planeweaver-core

La parte de Planeweaver que decide qué *es* una sesión.

Una mesa necesita un documento: el mapa, la niebla de guerra, las fichas, los
personajes, las notas. Necesita una regla sobre quién puede ver qué, y una
proyección que convierta ese documento en una imagen. Este repositorio son
esas tres cosas y nada más: ninguna ventana, ninguna E/S, ninguna GPU,
ningún framework.

Eso es lo que hace posible el resto de la plataforma. El cliente de
escritorio proyecta el documento sobre una segunda pantalla; el cliente web
lo renderiza en un canvas; el teléfono lo pide; el servidor lo guarda. Todos
están de acuerdo porque leen el mismo modelo, y están de acuerdo sobre la
niebla porque las reglas de la niebla viven aquí y no en cada cliente.

![La plataforma Planeweaver: el portátil del director, el proyector, el teléfono de cada jugador y una sesión en línea, todo sobre un mismo núcleo](docs/media/platform.png)

## El modelo, en palabras llanas

**El documento es la mesa.** Un `MapDocument` guarda el tamaño y la
cuadrícula del mapa, la niebla, las fichas, las capas, los personajes y las
notas, más una revisión que dice en qué estado está.

**La niebla es una cuadrícula, no una imagen.** Cada celda guarda dos bits
de estado —sin modificar, revelada u oculta— y las celdas tocadas guardan
un índice en una tabla pequeña de marcas de tiempo. Una niebla de
4096×4096 celdas con un 25% explorado cuesta 12 MB; una marca de tiempo
densa por celda habría costado 112 MB, y un mapa de ellas, 1,1 GB. La
niebla se dibuja como una textura y se muestrea sobre el mapa, así que su
coste no crece con la parte que se ha revelado.

![El mapa del director: el mapa entero, visto a través de la niebla semitransparente](docs/media/dm-view.png)

**La copia de los jugadores es una instantánea publicada.** Cuando el
director publica, las celdas reveladas de la niebla se vuelven un bit por
celda y las fichas se vuelven una lista, ambas selladas con la revisión en
la que se tomaron. La vista de los jugadores lee esa instantánea y nada
más. Un trazo que todavía se está pintando, o una ficha que se está
arrastrando, no están en ella.

![La imagen de los jugadores: la instantánea publicada, la niebla opaca y el mapa inexplorado completamente negro](docs/media/players-view.png)

**La proyección es una función pura.** Un documento y una cámara producen
una lista de dibujo: una lista de rectángulos, imágenes, líneas de
cuadrícula, texto y un elemento de niebla. La lista no sabe nada de wgpu,
WebGPU ni WebGL2, así que la misma función mueve a todos los clientes. La
decisión sobre qué puede ver un jugador se toma aquí, una sola vez, en el
visor y no en cada backend: un backend no puede equivocarse en la vista
de los jugadores por olvidar una regla.

**Las reglas de fusión también están aquí.** La niebla es un CRDT: una
celda que un dispositivo reveló y otro ocultó se resuelve como revelada, y
la resolución no depende del orden, así que dos dispositivos que editaron
la misma sesión por separado convergen al mismo estado. Las marcas de
tiempo son relojes lógicos híbridos, que es lo que permite fusionar sin
que un servidor tenga que arbitrar.

## Los crates

| Crate | Qué es |
|---|---|
| `planeweaver-core` | documentos de mapa, niebla de guerra, proyección, fichas, relojes y reglas de fusión. Sin UI, sin E/S, sin GPU. |
| `planeweaver-viewer` | documento + cámara → una lista de dibujo independiente del backend |
| `planeweaver-render` | el ejecutor wgpu de una lista de dibujo |
| `planeweaver-store` | persistencia local: notas, documentos, recursos direccionados por contenido |
| `planeweaver-legacy` | importador de un solo sentido para los datos de Dungeon Revealer Desktop |
| `planeweaver-api` | tipos de cable versionados, compartidos con el servidor |
| `planeweaver-backend-client` | el motor de sincronización offline-first |
| `planeweaver-extension-sdk` | el SDK para invitados WebAssembly |
| `planeweaver-extension-api` | la API de extensiones del anfitrión |
| `planeweaver-extension-host` | el cargador y el supervisor de extensiones |

Los nombres de paquete son `planeweaver-*`; los nombres de biblioteca son
`pw_*`, así que los crates se usan como `pw_core`, `pw_viewer` y compañía.

Las decisiones detrás de la estructura están en
[`docs/architecture.md`](docs/architecture.md).

## Compilación

Rust estable, sin GPU para los crates portables:

```sh
cargo test --workspace
cargo check -p planeweaver-core -p planeweaver-viewer \
    -p planeweaver-api -p planeweaver-extension-sdk --target wasm32-unknown-unknown
```

Las pruebas de GPU de `planeweaver-render` llevan `#[ignore]`; necesitan un
dispositivo.

## Estado

Esto es el núcleo de un producto que todavía se está construyendo. El
cliente de escritorio
([`planeweaver-desktop`](https://github.com/planeweaver-app/planeweaver-desktop))
funciona hoy sobre él; el cliente web, los compañeros móviles y el servidor
todavía no existen.

## Licencia

AGPL-3.0-or-later, salvo `planeweaver-extension-sdk`, que es Apache-2.0 para
que una extensión de terceros no quede arrastrada a la copyleft por
enlazarla. Ver [`docs/licensing.md`](docs/licensing.md).

Los gráficos son CC BY 4.0; el nombre y el icono se rigen por una
[política de marcas](https://github.com/planeweaver-app/.github/blob/main/TRADEMARK.md).
El mapa de batalla de las imágenes es el *Spooky Mausoleum* de DiceGrimorium
y no queda cubierto por esta licencia.

Los informes de seguridad van por el canal privado de vulnerabilidades de
GitHub; ver [`SECURITY.md`](SECURITY.md).
