<p align="center"><img src="assets/logo.png" alt="Mascota de cuaPHP (cúa de La Española)" width="144"></p>

<h1 align="center">cuaPHP</h1>

<h3 align="center">El motor PHP de nueva generación</h3>

<p align="center">
  <strong>Mantén PHP. Reinventa la forma en que PHP se ejecuta.</strong><br>
  Un motor de ejecución de PHP escrito en Rust, de código abierto,<br>
  diseñado para preservar el lenguaje, mejorar su rendimiento y fortalecer su seguridad.
</p>

<p align="center">
  <strong>Compatibilidad de PHP</strong> · <strong>Rust</strong> · <strong>Open Source</strong>
</p>

<p align="center">
  <a href="README.md">English</a> · Español
</p>

<p align="center">
  <a href="#nuestra-visión">Visión</a> ·
  <a href="#qué-queremos-construir">Ventajas</a> ·
  <a href="#compatibilidad">Compatibilidad</a> ·
  <a href="#arquitectura-propuesta">Arquitectura</a> ·
  <a href="#hoja-de-ruta">Roadmap</a> ·
  <a href="#contribuir">Contribuir</a>
</p>

**cuaPHP `0.1.0` (`cphp`) es una versión estable para un único perfil declarado: scripts de línea de comandos de PHP 8.5 y el servicio HTTP supervisado (`cphp serve`), en Linux x86-64.** Dentro de él, las aplicaciones de PHP sin framework, con sesiones y PDO (SQLite, PostgreSQL), funcionan sin tener PHP instalado. Laravel, Symfony, WordPress y Composer todavía no funcionan, y PHP ejecuta el código más rápido. Todo lo demás que aparece en esta página y no está en ese perfil es un objetivo.

> [!IMPORTANT]
> **Conoce su alcance antes de depender de ella.** `0.1.0` supera 209 de 209 pruebas propias en dos máquinas Linux (sin PHP instalado), 6.752 de las 14.069 pruebas oficiales congeladas de PHP 8.5.14 y una [prueba de carga de 24 horas](reports/v0.1.0-soak-24h.json) (12.016.983 peticiones, 0 fallos, −109 KiB de variación de memoria). Tiene 0 hallazgos de seguridad críticos, altos o medios abiertos tras nuestra auditoría asistida por IA, hallazgos menores aplazados a `0.2.0` y aún ninguna auditoría externa humana. Lee [Compatibilidad](COMPATIBILITY.md), [Seguridad](SECURITY.md) y la [guía de migración](docs/MIGRATION.md) (en inglés) antes de usarla.

## Pruébalo

Necesitas Linux x86-64, Rust 1.97.1 y los paquetes de desarrollo de SQLite, PCRE2, zlib y OpenSSL (`libsqlite3-dev libpcre2-dev zlib1g-dev libssl-dev` en Debian y Ubuntu).

```bash
git clone https://github.com/shamuel22/cuaphp && cd cuaphp
cargo build --release --locked

./target/release/cphp -r 'echo "Hola desde PHP ", PHP_VERSION, "\n";'
./target/release/cphp serve --root=examples/phpinfo --port=8000
```

| Documento (en inglés) | |
|---|---|
| [Guía de migración](docs/MIGRATION.md) | Qué funciona, qué no y cómo mover el tráfico sin riesgo |
| [Compatibilidad](COMPATIBILITY.md) | Resultados de las pruebas, exclusiones y carencias conocidas |
| [Uso del servicio](docs/SERVICE.md) | Límites, despliegue, vuelta atrás y política de mantenimiento |
| [Seguridad](SECURITY.md) | Auditoría del código nativo, dependencias y cómo avisar de un problema |
| [Optimizaciones](docs/OPTIMIZATIONS.md) y [benchmarks](reports/h8-benchmarks.md) | Incluye los casos en los que PHP es más rápido |

## Nuestra visión

> **No reinventar PHP. Reinventar la forma en que PHP se ejecuta.**

Para muchos de nosotros, PHP fue el principio de nuestra historia como desarrolladores. Con él construimos nuestros primeros sitios web, aprendimos a resolver problemas y descubrimos lo que podíamos crear.

Queremos contribuir a su futuro mediante un runtime independiente de Zend Engine, construido en Rust y guiado por la máxima compatibilidad posible con el ecosistema existente.

Nuestro objetivo es que puedas seguir escribiendo PHP, utilizar Composer, trabajar con tus frameworks favoritos y aprovechar una arquitectura de ejecución moderna. Queremos que cambiar el motor sea suficiente para obtener las mejoras fundamentales, sin modificar la lógica de las aplicaciones.

## Qué queremos construir

<table>
  <tr>
    <td width="50%" valign="top">
      <h3>⚡ Rendimiento</h3>
      <p>Una máquina virtual de bytecode eficiente, con caché de código y optimizaciones medibles. A largo plazo, explorar JIT y optimización guiada por perfiles.</p>
      <p><strong>Objetivo:</strong> reducir CPU, latencia y coste por petición correcta.</p>
    </td>
    <td width="50%" valign="top">
      <h3>🛡️ Seguridad de memoria</h3>
      <p>Un núcleo basado en Rust seguro, con fronteras nativas explícitas y auditables. Reducir la exposición a corrupción de memoria y fallos de segmentación.</p>
      <p><strong>Objetivo:</strong> un motor más resistente a fallos críticos.</p>
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <h3>🧠 Eficiencia de memoria</h3>
      <p>Representaciones compactas de valores, reutilización de código inmutable, copia al escribir y recolección de ciclos compatible con PHP.</p>
      <p><strong>Objetivo:</strong> atender más trabajo con los mismos recursos.</p>
    </td>
    <td width="50%" valign="top">
      <h3>🧵 Concurrencia nativa</h3>
      <p>Workers independientes, paralelismo multinúcleo y una arquitectura de E/S asíncrona. Conservar el orden y los efectos observables del código PHP.</p>
      <p><strong>Objetivo:</strong> escalar conexiones y solicitudes con eficiencia.</p>
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <h3>🚀 Arranque ultrarrápido</h3>
      <p>Precarga de programas verificados e investigación de instantáneas del estado inicial. Reutilizar el trabajo de arranque sin compartir datos privados entre peticiones.</p>
      <p><strong>Objetivo:</strong> reducir los cold starts de scripts y servicios.</p>
    </td>
    <td width="50%" valign="top">
      <h3>🔒 Aislamiento</h3>
      <p>Contextos independientes, cuotas de recursos, cancelación controlada y supervisión de workers. Separar aplicaciones con mecanismos del sistema operativo cuando sea necesario.</p>
      <p><strong>Objetivo:</strong> contener fallos y preservar la integridad de los datos.</p>
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <h3>🌐 WebAssembly</h3>
      <p>Investigar una versión portable del runtime para WASI y, mediante un anfitrión adecuado, el navegador. Cada entorno tendrá su propia matriz de compatibilidad.</p>
      <p><strong>Objetivo:</strong> llevar PHP a nuevos entornos de ejecución.</p>
    </td>
    <td width="50%" valign="top">
      <h3>📦 Binarios autónomos</h3>
      <p>Empaquetar el runtime, el código PHP, las dependencias y los recursos necesarios en un ejecutable cuando la plataforma lo permita.</p>
      <p><strong>Objetivo:</strong> facilitar la distribución y el despliegue.</p>
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <h3>🧩 Extensiones en Rust</h3>
      <p>Diseñar una API versionada para funciones, clases y servicios nativos, con contratos de propiedad, memoria y manejo de errores.</p>
      <p><strong>Objetivo:</strong> extensiones modernas, seguras y mantenibles.</p>
    </td>
    <td width="50%" valign="top">
      <h3>🔍 Observabilidad integrada</h3>
      <p>Diagnósticos de compatibilidad, métricas de CPU y memoria, perfiles de ejecución y trazas opcionales, respetando la privacidad de la aplicación.</p>
      <p><strong>Objetivo:</strong> comprender los problemas sin depender de configuraciones complejas.</p>
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <h3>♻️ Desarrollo y despliegue</h3>
      <p>Explorar recarga de código, generaciones coherentes de la aplicación, drenaje de workers y entornos reproducibles.</p>
      <p><strong>Objetivo:</strong> simplificar la operación de servicios PHP.</p>
    </td>
    <td width="50%" valign="top">
      <h3>🔌 PHP embebible</h3>
      <p>Ofrecer una biblioteca con instancias independientes para que otras aplicaciones puedan utilizar PHP como lenguaje de scripting.</p>
      <p><strong>Objetivo:</strong> integrar PHP en más tipos de software.</p>
    </td>
  </tr>
</table>

## Compatibilidad

El lenguaje, los datos y las aplicaciones existentes son el contrato que guía nuestras decisiones.

<table>
  <tr>
    <td width="33%" align="center"><h3>PHP</h3><p>Sintaxis, tipos, errores y semántica observable.</p></td>
    <td width="33%" align="center"><h3>Composer</h3><p>Dependencias, autoload y requisitos de plataforma.</p></td>
    <td width="33%" align="center"><h3>Frameworks</h3><p>Laravel, Symfony, WordPress y otras aplicaciones.</p></td>
  </tr>
</table>

La referencia será [el código fuente oficial de PHP](https://github.com/php/php-src), [su documentación](https://www.php.net/docs.php) y [su suite de pruebas PHPT](https://php.github.io/php-src/miscellaneous/writing-tests.html). Cada perfil de compatibilidad tendrá una versión de PHP, una plataforma, un conjunto de extensiones y pruebas identificables.

Una extensión binaria compilada para Zend no será automáticamente compatible con una máquina virtual independiente. Documentaremos estas diferencias y ofreceremos soporte progresivo para sus APIs y equivalentes.

### La experiencia que buscamos

El código de nuestra aplicación seguirá siendo PHP:

```php
<?php

function greet(string $name): string
{
    return "Hello, {$name}!";
}

echo greet('PHP');
```

Queremos llegar al punto en que dos motores ejecuten ese mismo programa, desde un saludo hasta una aplicación Laravel completa, con resultados observables equivalentes.

La validación incluirá errores, efectos secundarios, estados de salida, integridad de los datos, transacciones y separación de peticiones. Una respuesta aparentemente correcta nunca será evidencia suficiente si la base de datos terminó en un estado distinto.

## Arquitectura propuesta

<table width="100%">
  <tr>
    <th colspan="6" align="center">
      <h2>PHP Next-Generation Runtime</h2>
      <p>Compatibilidad con PHP y Composer</p>
    </th>
  </tr>
  <tr>
    <td colspan="6" align="center">↓</td>
  </tr>
  <tr>
    <th colspan="6" align="center">
      <h3>Rust Core Engine</h3>
      <p>Parser · Bytecode VM · Optimizer · JIT · Memory Manager</p>
    </th>
  </tr>
  <tr>
    <td colspan="6" align="center">↓</td>
  </tr>
  <tr>
    <td colspan="3" width="50%" valign="top" align="center">
      <h3>Parallel Runtime</h3>
      <p>Multithreading</p>
    </td>
    <td colspan="3" width="50%" valign="top" align="center">
      <h3>Async Runtime</h3>
      <p>E/S no bloqueante</p>
    </td>
  </tr>
  <tr>
    <td colspan="3" width="50%" valign="top" align="center">
      <h3>Isolates</h3>
      <p>Separación de aplicaciones</p>
    </td>
    <td colspan="3" width="50%" valign="top" align="center">
      <h3>Extension SDK</h3>
      <p>Extensiones en Rust</p>
    </td>
  </tr>
  <tr>
    <td colspan="3" width="50%" valign="top" align="center">
      <h3>HTTP Server</h3>
      <p>HTTP &amp; WebSockets</p>
    </td>
    <td colspan="3" width="50%" valign="top" align="center">
      <h3>CLI &amp; Compiler</h3>
      <p>Empaquetado y ejecución</p>
    </td>
  </tr>
  <tr>
    <td colspan="6" align="center">↓</td>
  </tr>
  <tr>
    <td colspan="2" width="33%" align="center">
      <strong>Servidores</strong>
    </td>
    <td colspan="2" width="33%" align="center">
      <strong>WebAssembly</strong>
    </td>
    <td colspan="2" width="33%" align="center">
      <strong>Binarios</strong>
    </td>
  </tr>
</table>

La implementación comenzará en Linux x86-64 con una versión de referencia de PHP 8.x fijada exactamente para las pruebas. Los demás destinos se incorporarán cuando puedan verificarse.

La ruta de ejecución del candidato será independiente de Zend. El intérprete oficial seguirá siendo una herramienta esencial de referencia y validación externa.

## Cómo mediremos el éxito

| Dimensión | Evidencia requerida |
| --- | --- |
| Compatibilidad | Pruebas oficiales y diferenciales, con resultados, exclusiones y pendientes visibles. |
| Rendimiento | Tiempo de ejecución, latencia, throughput y CPU por operación correcta. |
| Memoria | Pico, memoria retenida y consumo de todos los procesos. |
| Estabilidad | Pruebas prolongadas, recuperación ante fallos y ausencia de regresiones conocidas en el perfil publicado. |
| Portabilidad | Compilación y ejecución verificadas en cada destino anunciado. |

Las comparaciones incluirán PHP oficial con una configuración representativa y sus optimizaciones pertinentes. Publicaremos los resultados favorables y desfavorables, junto con los comandos, las versiones y la carga utilizada.

Rust permite construir con garantías de memoria más fuertes en su código seguro. Ningún lenguaje garantiza por sí solo la ausencia total de fallos, un consumo inferior o un rendimiento superior. Esas ventajas deberán demostrarse.

## Hoja de ruta

Organizada por dependencias. No existe una fecha de publicación comprometida. Una casilla marcada significa que el hito está completo para el perfil declarado.

- [x] **Fundamentos.** Referencia oficial, pruebas diferenciales y arquitectura mínima.
- [x] **Core.** Lexer, parser, bytecode, VM, CLI y tipos esenciales.
- [x] **Lenguaje.** Arrays, referencias, funciones, clases, excepciones y objetos modernos.
- [ ] **Ecosistema.** Biblioteca estándar, extensiones, autoload y dependencias Composer.
- [ ] **Aplicaciones reales.** Laravel y otros proyectos de referencia sin parches privados.
- [x] **Servidor.** HTTP/1.1, aislamiento de peticiones, workers, límites y supervisión.
- [x] **Optimización del arranque.** Caché de código, precarga y snapshots del estado inicial.
- [ ] **Velocidad de ejecución.** Intérprete más rápido, perfiles y JIT experimental.
- [ ] **Portabilidad.** Biblioteca embebible, binarios autónomos y WebAssembly.
- [ ] **Estabilidad.** La versión candidata y la documentación están hechas. Faltan la prueba de carga de 24 horas, una segunda máquina y los hallazgos abiertos de la auditoría de seguridad.

Cada entrega conservará las pruebas de las funcionalidades anteriores.

## Contribuir

Este proyecto aspira a crecer con la comunidad de PHP y Rust.

Los aportes más valiosos empiezan con una divergencia reproducible, una prueba de compatibilidad, una medición honesta o una mejora de documentación.

- Usa PHP oficial como referencia de comportamiento.
- Registra el caso mínimo y conserva sus pruebas.
- Mantén el núcleo seguro y las dependencias nativas auditables.
- Documenta los cambios de arquitectura y sus consecuencias.
- Valida las optimizaciones antes de afirmar sus beneficios.

Consulta [CONTRIBUTING.md](CONTRIBUTING.md) para conocer el flujo de trabajo, las reglas de compatibilidad y las comprobaciones obligatorias.

**Licencia:** Publicado bajo la [Licencia MIT](LICENSE).

---

<p align="center">
  <strong>Construido con respeto por PHP, con la mirada puesta en su futuro.</strong>
</p>

<p align="center">
  No reinventar PHP. Reinventar la forma en que PHP se ejecuta.
</p>
