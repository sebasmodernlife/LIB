<div align="center">
  <img src="assets/lib-logo.png" alt="LIB (Let It Be) Logo" width="240" />

  <h1>LIB — Let It Be</h1>
  <p><strong>Ambientes locales aislados de PostgreSQL con hidratación inteligente bajo demanda y versionado estilo Git.</strong></p>

  <p>
    <img src="https://img.shields.io/badge/status-MVP%20en%20desarrollo-orange?style=for-the-badge" alt="Status: MVP" />
    <img src="https://img.shields.io/badge/rust-2021%2F2024-DEA584?style=for-the-badge&logo=rust&logoColor=black" alt="Rust" />
    <img src="https://img.shields.io/badge/postgresql-16-4169E1?style=for-the-badge&logo=postgresql&logoColor=white" alt="PostgreSQL" />
    <img src="https://img.shields.io/badge/docker-ready-2496ED?style=for-the-badge&logo=docker&logoColor=white" alt="Docker" />
    <img src="https://img.shields.io/badge/license-GPL--2.0-blue?style=for-the-badge" alt="License: GPL-2.0" />
  </p>
</div>

---

> [!CAUTION]
> **AVISO IMPORTANTE — PROYECTO MVP EN DESARROLLO ACTIVO**
>
> **LIB (Let It Be)** se encuentra actualmente en fase **MVP (`v0.1.0-mvp`)** y bajo desarrollo activo.
> **No se recomienda su uso en proyectos reales ni contra bases de datos productivas.**
> Si decides probarlo en tus propios ambientes de desarrollo o QA, hazlo **bajo tu propia responsabilidad** y siempre utilizando credenciales estrictamente de **solo lectura (`READ ONLY`)** en el servidor remoto.

---

## ¿Qué es LIB y qué problema resuelve?

Trabajar en desarrollo local contra bases de datos compartidas (Dev/QA) suele traer tres dolores de cabeza clásicos:

1. **Pisar el trabajo de otros** al modificar tablas, datos o procedimientos almacenados en un ambiente compartido.
2. **Clonar bases gigantes** de decenas de gigabytes solo para probar un caso puntual en local.
3. **Perder el rastro del SQL** que realmente funcionó entre decenas de pruebas, errores y consultas exploratorias al momento de armar un script de pase a QA/Producción.

**LIB** resuelve los tres problemas creando un **ambiente local de PostgreSQL en Docker** con un **Proxy inteligente en el medio**:

* **Clona solo la estructura (DDL)** de tu base remota en modo *Read-Only* (tablas, llaves foráneas, vistas, funciones, secuencias).
* **Hidrata datos bajo demanda (*Cache-Miss*):** tu base local parte vacía (o con catálogos mínimos). Cuando consultas un registro que aún no está en local, LIB lo busca en remoto, resuelve automáticamente toda su cadena de llaves foráneas (`FK`) de padres a hijos, sincroniza secuencias (`setval`) y te devuelve el resultado de forma transparente.
* **Protege tus consultas:** reescribe automáticamente cualquier `SELECT` sin límite agregando `LIMIT 100` (configurable).
* **Registra y versiona tu trabajo estilo Git:** crea ramas locales aisladas (`lib branch`), revisa tus cambios (`lib status`), selecciona lo que sirve (`lib add` / `lib commit`) y exporta un script `.sql` limpio, ordenado y transaccional (`lib summary-doc`).

---

## Cómo funciona (Arquitectura y Flujo)

Tu aplicación, `psql`, DBeaver o DataGrip **no se conectan directo a Docker ni a QA**: se conectan al **Proxy de LIB (`127.0.0.1:5439`)**.

```text
┌────────────────────────────────────────────────────────────────────┐
│  Tu Cliente SQL / Backend App (psql, DBeaver, API, ORM)            │
│  URI: postgres://lib_local:lib_password@127.0.0.1:5439/app_local   │
└─────────────────────────────────┬──────────────────────────────────┘
                                  │ PostgreSQL Wire Protocol v3
                                  ▼
┌────────────────────────────────────────────────────────────────────┐
│                     LIB Proxy (127.0.0.1:5439)                     │
│  1. Analiza SQL (DDL / INSERT / UPDATE / DELETE / SELECT)          │
│  2. Reescribe SELECT sin límite -> agrega LIMIT 100                │
│  3. Detecta Cache-Miss (0 filas en local)                          │
│  4. Registra tus consultas en .lib/state.db (sin ruido interno)    │
└──────────────┬──────────────────────────────────┬──────────────────┘
               │                                  │
               │ Lectura / Escritura local        │ Solo Lectura (Cache-Miss / Preseed)
               ▼                                  ▼
┌──────────────────────────────┐    ┌────────────────────────────────┐
│   PostgreSQL Local (Docker)  │    │  PostgreSQL Remoto (Dev / QA)  │
│   127.0.0.1:5434             │    │  Solo Lectura (READ ONLY)      │
│   Esquema clonado + datos    │    │  Fuente de verdad del esquema  │
│   hidratados + tus cambios   │    │  y datos bajo demanda          │
└──────────────────────────────┘    └────────────────────────────────┘
               │
               ▼
┌──────────────────────────────┐
│  .lib/state.db (SQLite)      │
│  Ramas, query_log y commits  │
└──────────────────────────────┘
```

### ¿Qué pasa exactamente cuando ejecutas `SELECT * FROM orders WHERE id = 220;`?

```text
1. Tu cliente envía: SELECT * FROM orders WHERE id = 220;
2. LIB Proxy consulta tu Docker local -> 0 filas (Cache-Miss).
3. LIB consulta el remoto (READ ONLY) -> encuentra la orden 220 (con user_id = 75).
4. LIB inspecciona el grafo de llaves foráneas (FK):
      orders.user_id -> users.id (75) -> countries.id (3)
5. LIB inserta en tu Docker local en orden topológico (padres antes que hijos):
      countries (id=3) -> users (id=75) -> orders (id=220)
   usando ON CONFLICT DO NOTHING y ajustando secuencias (setval).
6. LIB re-ejecuta tu consulta en local y te entrega la fila 220 como si siempre hubiera estado ahí.
7. En .lib/state.db solo se registra tu SELECT original (nunca los INSERT internos de hidratación).
```

---

## Requisitos Previos e Instalación

### Requisitos
* **Rust** (toolchain estable, `cargo` y `rustc`).
* **Docker** en ejecución (Docker Desktop en macOS/Windows o Docker Engine en Linux).
* Un cliente PostgreSQL opcional para pruebas rápidas (`psql`, DBeaver, DataGrip, TablePlus, etc.).

### Instalación desde el código fuente

```bash
git clone <URL_DE_TU_REPOSITORIO>
cd lib-mvp-starter-v2

# Compilar e instalar el binario `lib` globalmente en ~/.cargo/bin
cargo install --path . --force

# Verificar instalación y ver el banner + comandos disponibles
lib --help
```

---

## Configuración: Cómo conectar tus ambientes (`lib.toml`)

Crea un archivo `lib.toml` en la raíz de tu proyecto para indicarle a LIB de dónde leer el esquema/datos (remoto) y cómo levantar tu instancia local en Docker.

```toml
[project]
name = "mi-proyecto"

[remote]
# Conexión al servidor Dev/QA (SIEMPRE usar un usuario de solo lectura)
url = "postgres://readonly_user:readonly_pass@mi-servidor-qa.empresa.local:5432/mi_db_qa"
# Fuerza `SET default_transaction_read_only = on` en cada sesión remota
enforce_readonly = true

[local]
# Motor de contenedores (en el MVP se soporta "docker")
runtime = "docker"
image = "postgres:16-alpine"
container_name = "lib-mi-proyecto-local"
host = "127.0.0.1"
port = 5434
database = "app_local"
user = "lib_local"
password = "lib_password"

[proxy]
# Dirección donde escuchará el Proxy de LIB (aquí conectas tu App / IDE / psql)
listen_addr = "127.0.0.1:5439"
# Límite automático para SELECT sin cláusula LIMIT
default_select_limit = 100
# Profundidad máxima al resolver cadenas de llaves foráneas (evita bucles infinitos)
max_fk_depth = 5

[preseed]
# Tablas catálogo pequeñas que conviene pre-cargar completas al inicio
tables = ["countries", "categories"]
# Tope de filas por tabla durante `lib preseed`
max_rows_per_table = 500
```

> **Consejo para conectar tu Backend o ORM (Node, .NET, Python, Go, Java):**
> Simplemente reemplaza tu variable `DATABASE_URL` local por la URI del proxy que te entrega `lib creds --format uri`:
> `DATABASE_URL="postgres://lib_local:lib_password@127.0.0.1:5439/app_local"`

---

## Guía Completa Paso a Paso (Flujo Real de Principio a Fin)

Este recorrido muestra exactamente qué hace cada comando y qué deberías ver en tu terminal.

### Paso 1 — Inicializar el ambiente local (`lib init`)

Levanta tu contenedor Docker local, clona todo el esquema desde el servidor remoto en modo *Read-Only*, inicializa `.lib/state.db` y te entrega automáticamente las credenciales de conexión:

```bash
lib init
```

Salida esperada:
```text
INFO lib_cli::cli: Schema synced: 6 tables, 15 constraints, 1 views, 1 functions
============================================================
  LIB Environment Ready — Branch: main
  Container: lib-mi-proyecto-local (7e72b9882c6f)
============================================================
  [Recommended] Connection via LIB Proxy:
    Host     : 127.0.0.1
    Port     : 5439
    Database : app_local
    User     : lib_local
    Password : lib_password
    URI      : postgres://lib_local:lib_password@127.0.0.1:5439/app_local

  [Debug Only] Direct Docker Container Connection:
    Host     : 127.0.0.1
    Port     : 5434
    URI      : postgres://lib_local:lib_password@127.0.0.1:5434/app_local
    WARNING  : Bypassing the LIB proxy disables lazy hydration
               and query logging for `lib summary-doc`.
============================================================
```

Si necesitas consultar estas credenciales más tarde (o inyectarlas en un script):

```bash
lib creds                       # Tabla legible de la rama activa
lib creds --format uri          # Solo la URI de conexión al proxy
lib creds --format env          # Variables PGHOST, PGPORT, PGUSER, PGPASSWORD, PGDATABASE
lib creds --format json         # Formato JSON para automatizaciones
lib creds --branch main         # Credenciales de una rama específica
```

---

### Paso 2 — Pre-cargar tablas catálogo (`lib preseed`)

Carga de forma idempotente las tablas configuradas en `[preseed]` (puedes ejecutarlo varias veces sin duplicar filas):

```bash
lib preseed
```

Salida esperada:
```text
Pre-seed completed: 2 table(s), 9 row(s) inserted.
- countries: 5 row(s) inserted
- categories: 4 row(s) inserted
```

---

### Paso 3 — Levantar el Proxy de LIB (`lib up`)

Abre una **Terminal 1** y deja el proxy escuchando en el puerto `5439`:

```bash
lib up
```

---

### Paso 4 — Consultar datos con Hidratación Automática y Protección `LIMIT 100`

En una **Terminal 2** (o desde DBeaver / DataGrip / tu aplicación), conéctate al puerto **`5439`**:

#### A) Cache-Miss con resolución de Llaves Foráneas (`FK`)
Aunque tu tabla local `orders` y `users` estén vacías, ejecuta:

```bash
psql "postgres://lib_local:lib_password@127.0.0.1:5439/app_local" \
  -c "SELECT * FROM orders WHERE id = 220;"
```

LIB detecta 0 filas locales, trae desde remoto el registro `orders.id = 220` junto a su padre `users` y `countries`, sincroniza las secuencias y responde al instante:

```text
 id  | user_id |  status   | total  |         created_at
-----+---------+-----------+--------+----------------------------
 220 |      75 | completed | 556.25 | 2026-12-16 22:41:51.576599
(1 row)
```

#### B) Protección automática `LIMIT 100`
Si lanzas una consulta abierta sobre una tabla con miles de filas:

```bash
psql "postgres://lib_local:lib_password@127.0.0.1:5439/app_local" \
  -c "SELECT * FROM orders;"
```

El proxy reescribe la sentencia a `SELECT * FROM orders LIMIT 100` antes de ejecutarla. Si tú escribes explícitamente un `LIMIT 10`, LIB respeta tu límite original.

---

### Paso 5 — Crear una rama aislada y desarrollar tus cambios (`lib branch`)

¿Vas a probar una nueva funcionalidad o refactorizar un procedimiento almacenado sin ensuciar `main`? Crea una rama local aislada:

```bash
lib branch feature-pagos
```

LIB crea un ambiente aislado para `feature-pagos`, la marca como rama activa e **imprime automáticamente sus nuevas credenciales**.

Ahora ejecuta tus cambios DDL y DML a través del proxy (`5439`):

```bash
# Crear una tabla nueva
psql "postgres://lib_local:lib_password@127.0.0.1:5439/app_local" \
  -c "CREATE TABLE IF NOT EXISTS payment_audit (id SERIAL PRIMARY KEY, order_id INT NOT NULL, note TEXT);"

# Insertar y actualizar datos de prueba
psql "postgres://lib_local:lib_password@127.0.0.1:5439/app_local" \
  -c "INSERT INTO payment_audit (order_id, note) VALUES (220, 'pago verificado');"

psql "postgres://lib_local:lib_password@127.0.0.1:5439/app_local" \
  -c "UPDATE payment_audit SET note = 'pago confirmado' WHERE order_id = 220;"

# Crear un procedimiento almacenado
psql "postgres://lib_local:lib_password@127.0.0.1:5439/app_local" -c "
CREATE OR REPLACE PROCEDURE sp_mark_order_shipped(p_order_id INT)
LANGUAGE plpgsql AS \$\$
BEGIN
    UPDATE orders SET status = 'shipped' WHERE id = p_order_id;
END;
\$\$;
"
```

---

### Paso 6 — Revisar y confirmar cambios estilo Git (`status` → `add` → `commit`)

Revisa todo lo que LIB capturó automáticamente mientras trabajabas:

```bash
lib status
```

Salida esperada:
```text
On branch: feature-pagos
Container: lib-mi-proyecto-local-feature-pagos (127.0.0.1:5435)
Commits  : 0

Staged queries (0):

Unstaged queries (4):
  [#  1] DDL    CREATE TABLE IF NOT EXISTS payment_audit (id SERIAL PRIMARY KEY, order_id INT NOT NULL, note TEXT);
  [#  2] INSERT INSERT INTO payment_audit (order_id, note) VALUES (220, 'pago verificado');
  [#  3] UPDATE UPDATE payment_audit SET note = 'pago confirmado' WHERE order_id = 220;
  [#  4] DDL    CREATE OR REPLACE PROCEDURE sp_mark_order_shipped(p_order_id INT) ...
```

Selecciona solo las sentencias que realmente quieres conservar y crea un commit local:

```bash
# Agregar por IDs específicos (o usa `lib add all` para seleccionar todas)
lib add 1 2 3 4

# Verificar staging
lib status

# Crear commit local
lib commit -m "feat: auditoria de pagos y SP de despacho"
```

---

### Paso 7 — Generar el script limpio de despliegue (`lib summary-doc`)

Cuando termines tu desarrollo y necesites entregar un script `.sql` limpio para QA o DBA, LIB ordena automáticamente **DDL antes que DML**, excluye consultas fallidas y envuelve todo en una transacción (`BEGIN; ... COMMIT;`):

```bash
# Exportar solo DDL + INSERT + UPDATE confirmados a un archivo .sql
lib summary-doc --only-committed --type ddl,insert,update -o deploy_feature_pagos.sql
```

También puedes usar el **modo interactivo (`-i`)** para elegir manualmente qué sentencias incluir desde tu terminal:

```bash
lib summary-doc -i -o deploy_custom.sql
```

Contenido generado en `deploy_feature_pagos.sql`:

```sql
-- ============================================================
-- LIB (Let It Be) · Deployment Summary Script
-- Branch        : feature-pagos
-- Statements    : 4
-- Transactional : true
-- ============================================================

BEGIN;

-- --- DDL Statements ---
-- [#1] DDL
CREATE TABLE IF NOT EXISTS payment_audit (id SERIAL PRIMARY KEY, order_id INT NOT NULL, note TEXT);

-- [#4] DDL
CREATE OR REPLACE PROCEDURE sp_mark_order_shipped(p_order_id INT)
LANGUAGE plpgsql AS $$
BEGIN
    UPDATE orders SET status = 'shipped' WHERE id = p_order_id;
END;
$$;

-- --- DML Statements ---
-- [#2] INSERT
INSERT INTO payment_audit (order_id, note) VALUES (220, 'pago verificado');

-- [#3] UPDATE
UPDATE payment_audit SET note = 'pago confirmado' WHERE order_id = 220;

COMMIT;
```

---

## Referencia Rápida de Comandos CLI

| Comando | Descripción | Flags principales |
| :--- | :--- | :--- |
| `lib --help` / `-h` | Muestra el banner corporativo y la ayuda general. | — |
| `lib init` | Levanta el contenedor local, clona el esquema remoto (*Read-Only*) y muestra credenciales. | `-c, --config <FILE>` |
| `lib preseed` | Pre-carga tablas catálogo desde remoto de forma idempotente. | `-c, --config <FILE>` |
| `lib up` / `lib proxy` | Inicia el Proxy PostgreSQL Wire Protocol v3 (`127.0.0.1:5439`). | `-c, --config <FILE>` |
| `lib creds` / `lib credentials` | Muestra las credenciales del ambiente/rama actual. | `--branch`, `--format <table\|uri\|env\|json>`, `--direct` |
| `lib branch [NAME]` | Lista las ramas locales o crea una nueva rama aislada con credenciales automáticas. | `-c, --config <FILE>` |
| `lib status` | Muestra la rama activa, commits, queries en *staging* y *unstaged*. | `-c, --config <FILE>` |
| `lib add <IDS\|all>` | Pasa una o más consultas del historial al área de *staging*. | IDs separados por espacio o `all` |
| `lib commit -m "<MSG>"` | Confirma localmente las consultas en *staging*. | `-m, --message <MSG>` |
| `lib summary-doc` | Exporta un script `.sql` ordenado y transaccional listo para despliegue. | `--branch`, `--type`, `-o/--output`, `-i/--interactive`, `--only-committed`, `--no-tx` |

---

## Probar LIB con el Entorno Docker Incluido

El repositorio trae un `docker-compose.test.yml` que simula un servidor **Remoto QA (`5433`)** con datos precargados (`countries`, `categories`, `users`, `orders`, `products`, `order_items`) y un **Local LIB (`5434`)** limpio.

```bash
# 1. Levantar los contenedores de prueba
docker compose -f docker-compose.test.yml up -d

# 2. Verificar que ambos estén saludables (healthy)
docker compose -f docker-compose.test.yml ps

# 3. Ejecutar toda la suite (unitarios, integración y E2E completo en Docker)
cargo test -- --include-ignored --test-threads=1 --nocapture

# 4. (Opcional) Apagar y limpiar contenedores al terminar
docker compose -f docker-compose.test.yml down -v
```

---

## Roadmap (Fase 2)

Funcionalidades planificadas para las siguientes iteraciones post-MVP:

* [ ] **Soporte para Podman** además de Docker (`runtime = "podman"`).
* [ ] **`lib push`:** aplicación controlada de scripts validados hacia ambientes remotos autorizados.
* [ ] **Merge y diff entre ramas locales** (`lib merge`, `lib diff`).
* [ ] **Soporte completo de *Extended Query Protocol*** (`Parse`/`Bind`/`Execute`) para hidratación transparente con drivers preparados (JDBC, Npgsql, asyncpg, pgx).
* [ ] **Snapshots rápidos** mediante *copy-on-write* o volúmenes clonados para ramas instantáneas.

---

## Licencia

Este proyecto se distribuye bajo la **GNU General Public License v2.0 (GPL-2.0)** — exactamente la misma licencia utilizada por **Git**.

Consulta el archivo [`LICENSE`](LICENSE) en la raíz del repositorio para conocer los términos completos. En resumen: eres libre de usar, estudiar, modificar y redistribuir este software bajo la condición de mantener los avisos de copyright y distribuir cualquier trabajo derivado bajo la misma licencia GPL-2.0, **sin ninguna garantía** (*AS IS*).