# Navak <img align="right" src="docs/images/navak.png" width="72" height="72" alt="">

[English](README.md) · [Русский](README.ru.md) · [Հայերեն](README.hy.md) · Español

**Navak es un cliente de escritorio ligero para Codex CLI y Claude Code.** En Windows, todos tus proyectos comparten una ventana nativa escrita en Rust. Cuando una compilación necesita memoria, puedes cerrar la ventana. El motor mantiene las sesiones en marcha hasta que vuelvas.

Con el espacio de trabajo vacío en cuatro máquinas virtuales Windows, Navak y su motor usaron **32,46 MiB de RAM privada**. En las mismas máquinas, Codex Monitor usó **103,21 MiB** y OpenCodexUI, **197,90 MiB**. Son las medianas de todos los procesos de cada cliente, sin ninguna tarea del agente en curso. [Resultados y método](docs/benchmarks/desktop.md)

**Windows x64** · `Navak.Desktop-win-Setup.exe` · [Prueba de instalación](https://github.com/manch1915/Navak/actions/runs/50449167342/job/155663148612) · [Versiones en GitHub](https://github.com/manch1915/Navak/releases)

**[Otras plataformas](docs/user/en/unix-desktop.md)** · Ubuntu 24.04 x86-64 y macOS 15+ con Apple silicon cuentan con una beta nativa para chats de Codex en modo de solo lectura.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/main-dark.png">
  <img src="docs/images/main-light.png" alt="Ventana de Navak con la lista de proyectos y una conversación abierta">
</picture>

La ventana de chat de Windows utiliza GPUI. Las vistas previas web se abren en un proceso aparte cuando las necesitas.

[Tema claro](docs/images/main-light.png) · [Tema oscuro](docs/images/main-dark.png) · [Ventana de Linux](docs/images/linux.png)

## Memoria y tiempo de inicio

Las descargas para Windows ocuparon **15,18 MiB** en el caso de Codex Monitor 0.7.67 (MSI), **54,91 MiB** para la versión candidata de Navak 0.1.1 (instalador EXE) y **235,45 MiB** para OpenCodexUI 1.16.0 (EXE portátil).

En las mismas cuatro máquinas, la mediana desde el inicio hasta que la ventana respondió a un mensaje de Windows fue de **86 ms para Navak** y **609 ms para Codex Monitor**. Diez segundos después de cerrar la ventana, el motor de Navak usaba **11,64 MiB** de RAM privada. Codex Monitor ya había terminado.

En Ubuntu 24.04, la ventana GTK vacía usó **63,77 MiB de memoria privada** y apareció en **0,57 segundos**. Son las medianas de tres inicios en una pantalla virtual X11 con Cairo, sin ningún agente en ejecución. [Datos de la prueba](docs/benchmarks/linux-window.json)

Un motor en reposo, un chat abierto y un agente en ejecución consumen cantidades distintas. La prueba de la versión publicada mide el árbol completo de procesos de cada cliente. [Método y clientes comparados](docs/benchmarks/desktop.md)

## Primeros pasos en Windows

Necesitas Windows 10 u 11 de 64 bits. La interfaz está disponible en inglés y ruso. Instala al menos uno de los dos agentes e inicia sesión desde un terminal. Navak usará ese programa para ejecutar tus tareas. [Instalar Codex CLI](https://developers.openai.com/codex/cli/) · [Instalar Claude Code](https://code.claude.com/docs/en/setup)

Si ya usas Skiff, migra tu perfil antes de ejecutar el instalador de Navak o de abrir la aplicación. La migración copia la base de datos de sesiones y la configuración en un perfil independiente de Navak. [Migrar el perfil, en inglés](docs/user/en/migrate-from-skiff.md)

Para compilar Navak, instala Rust estable para MSVC, las herramientas de compilación de C++ de Visual Studio con el SDK de Windows y Git for Windows. Desde la raíz del repositorio, ejecuta estos comandos en PowerShell. El primero compila la ventana, el motor y el cliente de línea de comandos.

```powershell
cargo build --locked --bin navak --bin navak-engine --bin navak-app
.\target\debug\navak-app.exe
```

Pulsa `Ctrl+N`, elige un agente y un proyecto de la lista y escribe tu primer mensaje. Si la carpeta aún no aparece, puedes iniciar la sesión desde PowerShell. Sustituye la ruta por la de tu proyecto.

```powershell
.\target\debug\navak.exe new --agent codex --cwd C:\Projects\demo "¿Cuál es el archivo de entrada de la aplicación?"
```

## Trabajar con varias sesiones

- Pulsa `Ctrl+\` para abrir otra conversación junto a la actual. Puedes mostrar hasta cuatro paneles. Con `Ctrl+Alt+A` pasas a la siguiente sesión que espera tu respuesta.
- Si se te ocurre algo mientras el agente trabaja, escribe otro mensaje. Por defecto, `Enter` lo deja en la cola para el siguiente turno. Con `Ctrl+Enter` puedes darle indicaciones para el turno en curso cuando termine la llamada a la herramienta.
- Al crear la sesión, puedes asignarle su propio árbol de trabajo de Git. Revisa los cambios con `Ctrl+Alt+D` y abre un terminal en el proyecto para ejecutar las pruebas.
- Abre la bandeja de salida con `Ctrl+Shift+O` para revisar las acciones que tus reglas hayan dejado pendientes, como un `git push` que el motor haya reconocido. Puedes aprobar o rechazar cada solicitud. [Permisos y bandeja de salida, en inglés](docs/user/en/permissions-and-outbox.md)

El motor se ejecuta por separado. Puede suspender una sesión inactiva y reanudarla cuando envíes otro mensaje. Si varias sesiones necesitan el mismo servidor MCP, Navak puede iniciarlo cuando se use por primera vez y compartirlo según las reglas de ese servidor. [Guía de sesiones, en inglés](docs/user/en/sessions.md) · [Comandos de la CLI, en inglés](docs/user/en/cli.md)

## Buscar en el historial

Con `Ctrl+Shift+F` puedes buscar mensajes en las conversaciones que tus agentes han guardado en el equipo. La primera búsqueda puede devolver resultados parciales mientras el motor crea el índice. [Mediciones de búsqueda e instrucciones para reproducirlas, en inglés](docs/benchmarks/history-search.md)

## Proyecto

[Guía de uso, en inglés](docs/user/en/README.md) · [Instalación y actualizaciones en Windows, en inglés](docs/user/en/install.md) · [Planes de desarrollo, en inglés](ROADMAP.md) · [Licencia Apache 2.0](LICENSE)
