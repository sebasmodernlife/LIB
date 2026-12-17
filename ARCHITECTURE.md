# ARCHITECTURE.md — Arquitectura del MVP de LIB (Let It Be)

> **Rol responsable:** `[ARQ]` Arquitecto de Software  
> **Tareas cubiertas:** `T-0.1` (Arquitectura modular y traits base) y `T-0.2` (Esquema formal de `lib.toml`).

---

## 1. Visión General y Flujo de Datos

**LIB (Let It Be)** opera como una CLI + Proxy PostgreSQL local que aísla el desarrollo contra bases de datos compartidas (Dev/QA) sin clonar datos completos ni requerir agentes en el servidor remoto.

```text
+-------------------+       TCP / PG Wire v3        +------------------------+
| Cliente SQL / App | ----------------------------> |  LIB Proxy (127.0.0.1) |
| (psql, DBeaver)   | <---------------------------- |  :5439 (configurable)  |
+-------------------+                               +-----------+------------+
                                                                |
                        +---------------------------------------+---------------------------------------+
                        |                                       |                                       |
                        v                                       v                                       v
           +------------+------------+            +-------------+-------------+           +-------------+-------------+
           | sql_analyzer (sqlparser)|            |   hydrator (Lazy / FK)    |           |  store (.lib/state.db)    |
           | - Clasifica DDL/DML/SEL |            | - Cache-Miss SELECT WHERE |           |  - Ramas y credenciales   |
           | - Inyecta LIMIT N       |            | - Grafo FK topológico     |           |  - query_log / commits    |
           +-------------------------+            | - setval() secuencias     |           +---------------------------+
                                                  +------+-------------+------+
                                                         |             |
                                    READ-ONLY estricto   |             | Lectura / Escritura local
                                                         v             v
                                          +--------------+--+       +--+--------------------+
                                          | BD Remota QA    |       | PostgreSQL Local      |
                                          | (pg-remote-qa)  |       | (Docker: pg-local-lib)|
                                          +-----------------+       +-----------------------+
```

### Principios de Seguridad y Operación
1. **Inmutabilidad remota:** Toda conexión hacia `[remote]` debe ejecutar `SET default_transaction_read_only = on` inmediatamente tras conectar. LIB jamás ejecuta `INSERT`, `UPDATE`, `DELETE` ni `DDL` en remoto.
2. **Hidratación perezosa:** El esquema se sincroniza inicialmente sin datos (`schema-only`); los registros se cargan bajo demanda (`preseed` o `cache-miss`).
3. **Trazabilidad local:** Toda sentencia procesada por el proxy se registra en `.lib/state.db` para su posterior rescate y ordenamiento mediante `lib summary-doc`.

---

## 2. Arquitectura de Módulos en Rust (`src/`)

```text
src/
├── main.rs              # Punto de entrada, inicialización de tracing y dispatch CLI
├── lib.rs               # Re-exportación de módulos públicos para binario y tests de integración
├── error.rs             # Tipos de error unificados (thiserror / anyhow)
├── cli/
│   ├── mod.rs           # Definición clap (Parser, Subcommand), banner ASCII (NO_COLOR)
│   └── output.rs        # Formateadores de credenciales (table, uri, env, json) y mensajes UX
├── config/
│   └── mod.rs           # Carga, deserialización y validación de lib.toml
├── runtime/
│   ├── mod.rs           # Trait ContainerRuntime y modelos (ContainerSpec, ContainerInfo)
│   └── docker.rs        # Implementación DockerRuntime (preparado para Podman en Fase 2)
├── store/
│   ├── mod.rs           # Trait StateStore y modelos (BranchState, QueryLogEntry, CommitRecord)
│   └── sqlite.rs        # Implementación SqliteStore sobre .lib/state.db
├── sql_analyzer/
│   └── mod.rs           # Parseo con sqlparser (PostgreSqlDialect), clasificación e inyección LIMIT
├── hydrator/
│   └── mod.rs           # Sincronización de esquema, preseed, resolución FK topológica y setval
└── proxy/
    └── mod.rs           # Listener TCP (tokio), Wire Protocol v3 e integración con QueryInterceptor
```

### Responsabilidades por Módulo

| Módulo | Responsabilidad principal | Dependencias clave |
| :--- | :--- | :--- |
| `cli` | UX de terminal, `before_help` con `assets/banner.txt`, subcomandos (`init`, `branch`, `credentials`/`creds`, `preseed`, `up`/`proxy`, `status`, `add`, `commit`, `summary-doc`). | `clap`, `serde_json` |
| `config` | Lectura y validación estricta de `lib.toml` (puertos, URL remota, políticas de proxy y preseed). | `toml`, `serde`, `url` |
| `runtime` | Ciclo de vida de contenedores locales (`create`, `start`, `stop`, `remove`, `inspect`, `exec`). | `tokio::process` / `bollard` |
| `store` | Persistencia en `.lib/state.db` (SQLite) de ramas, credenciales locales, historial de queries y commits. | `rusqlite` |
| `sql_analyzer` | AST con `sqlparser`: clasifica (`DDL`, `INSERT`, `UPDATE`, `DELETE`, `SELECT`), extrae tablas y reescribe `SELECT` sin `LIMIT`. | `sqlparser` |
| `hydrator` | Introspección/copia de esquema, resolución recursiva de llaves foráneas (`FK`), inserción ordenada y `setval`. | `tokio-postgres`, `deadpool-postgres` |
| `proxy` | Proxy TCP PostgreSQL v3: handshake, forwarding Simple/Extended Query y hooks de intercepción. | `tokio::net`, `bytes` |

---

## 3. Contratos y Traits Base

### 3.1 `ContainerRuntime` (`runtime/mod.rs`)
Abstrae el motor de contenedores para soportar Docker en el MVP y Podman en Fase 2 sin acoplar la lógica de negocio. Se selecciona mediante `create_runtime(kind: &str)` y `RuntimeKind` (`Docker` | `Podman`).

```rust
#[async_trait::async_trait]
pub trait ContainerRuntime: Send + Sync {
    fn runtime_kind(&self) -> RuntimeKind;
    async fn is_available(&self) -> Result<(), LibError>;
    async fn ensure_postgres(&self, spec: &ContainerSpec) -> Result<ContainerInfo, LibError>;
    async fn inspect(&self, name_or_id: &str) -> Result<Option<ContainerInfo>, LibError>;
    async fn wait_ready(&self, name_or_id: &str, user: &str, database: &str, timeout_secs: u64) -> Result<(), LibError>;
    async fn start(&self, name_or_id: &str) -> Result<(), LibError>;
    async fn stop(&self, name_or_id: &str) -> Result<(), LibError>;
    async fn remove(&self, name_or_id: &str) -> Result<(), LibError>;
    async fn status(&self, name_or_id: &str) -> Result<ContainerStatus, LibError>;
}
```

### 3.2 `QueryInterceptor` (`proxy/mod.rs`)
Desacopla el protocolo de red del análisis SQL, hidratación y auditoría.

```rust
#[async_trait::async_trait]
pub trait QueryInterceptor: Send + Sync {
    /// Analiza y opcionalmente reescribe la sentencia antes de enviarla al PostgreSQL local.
    async fn before_query(&self, ctx: &QueryContext, raw_sql: &str) -> Result<InterceptedQuery, LibError>;

    /// Se invoca cuando un SELECT en local retorna 0 filas (candidato a Cache-Miss).
    async fn on_empty_select(&self, ctx: &QueryContext, parsed: &AnalyzedQuery) -> Result<HydrationResult, LibError>;

    /// Registra el resultado de ejecución en StateStore.
    async fn after_query(&self, ctx: &QueryContext, record: &QueryExecutionRecord) -> Result<(), LibError>;
}
```

### 3.3 `StateStore` y Esquema `.lib/state.db` (`store/mod.rs`, `T-1.1`)
Contrato de persistencia en `.lib/state.db` (SQLite) para metadatos del proyecto, credenciales por rama y trazabilidad de queries.

```rust
pub trait StateStore: Send + Sync {
    fn init_schema(&self) -> Result<(), LibError>;
    fn set_meta(&self, key: &str, value: &str) -> Result<(), LibError>;
    fn get_meta(&self, key: &str) -> Result<Option<String>, LibError>;
    fn save_branch(&self, branch: &BranchRecord) -> Result<(), LibError>;
    fn get_branch(&self, name: &str) -> Result<Option<BranchRecord>, LibError>;
    fn list_branches(&self) -> Result<Vec<BranchRecord>, LibError>;
    fn get_active_branch(&self) -> Result<Option<BranchRecord>, LibError>;
    fn set_active_branch(&self, name: &str) -> Result<(), LibError>;
    fn append_query_log(&self, entry: &QueryLogEntry) -> Result<i64, LibError>;
}
```

#### Tablas en `.lib/state.db`
- `project_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL)`: versión de esquema, nombre de proyecto y metadata no sensible.
- `branches (name TEXT PRIMARY KEY, container_name, container_id, runtime, local_host, local_port, proxy_host, proxy_port, database_name, db_user, db_password, is_active, created_at, updated_at)`: credenciales y estado de cada rama aislada.
- `query_log (id INTEGER PRIMARY KEY AUTOINCREMENT, branch, query_type, raw_sql, tables_json, status, created_at)`: historial de sentencias para `status`/`add`/`commit`/`summary-doc`.

---

## 4. Estructura del Directorio `.lib/`

Al ejecutar `lib init`, se crea en la raíz del proyecto:

```text
.lib/
├── state.db          # Base SQLite con ramas, credenciales, query_log, staging y commits
└── exports/          # Carpeta por defecto para scripts generados por `lib summary-doc`
```

> `.lib/` debe permanecer fuera de control de versiones remoto si contiene credenciales locales de desarrollo.

---

## 5. Esquema Formal de `lib.toml` (`T-0.2`)

El archivo `lib.toml` (referenciado por [lib.example.toml](file:///Users/sebastian/Development/LIB-Project/lib-mvp-starter-v2/lib.example.toml)) define la configuración declarativa del proyecto.

### Secciones y Campos

#### `[project]`
| Campo | Tipo | Requerido | Default | Descripción |
| :--- | :--- | :--- | :--- | :--- |
| `name` | `string` | Sí | — | Identificador del proyecto (usado como prefijo de metadatos). |
| `default_branch` | `string` | No | `"main"` | Nombre de la rama inicial creada en `lib init`. |

#### `[remote]`
| Campo | Tipo | Requerido | Default | Descripción |
| :--- | :--- | :--- | :--- | :--- |
| `connection_url` | `string` | Sí | — | URI PostgreSQL (`postgres://user:pass@host:port/db`). |
| `read_only_enforced` | `bool` | No | `true` | Fuerza `SET default_transaction_read_only = on` en toda sesión remota. |

#### `[local]`
| Campo | Tipo | Requerido | Default | Descripción |
| :--- | :--- | :--- | :--- | :--- |
| `runtime` | `string` | No | `"docker"` | Motor de contenedores (`"docker"` en MVP; `"podman"` reservado Fase 2). |
| `postgres_image` | `string` | No | `"postgres:16-alpine"` | Imagen Docker para el contenedor local. |
| `container_name` | `string` | No | `"lib-<project>"` | Nombre del contenedor local. |
| `host` | `string` | No | `"127.0.0.1"` | Host donde escucha el puerto mapeado del contenedor local. |
| `port` | `u16` | No | `5434` | Puerto local mapeado al `5432` del contenedor. |
| `user` | `string` | No | `"lib_local"` | Usuario administrador local del contenedor. |
| `password` | `string` | No | `"lib_password"` | Contraseña local del contenedor. |
| `database` | `string` | No | `"app_local"` | Nombre de la base de datos local. |

#### `[proxy]`
| Campo | Tipo | Requerido | Default | Descripción |
| :--- | :--- | :--- | :--- | :--- |
| `listen_addr` | `string` | No | `"127.0.0.1:5439"` | Dirección `ip:puerto` donde escucha el proxy LIB. |
| `default_select_limit` | `u64` | No | `100` | Tope `LIMIT N` inyectado cuando un `SELECT` no especifica `LIMIT`. `0` desactiva la reescritura. |
| `enable_lazy_hydration` | `bool` | No | `true` | Activa la resolución de `Cache-Miss` contra `[remote]`. |
| `max_fk_depth` | `u8` | No | `5` | Profundidad máxima al recorrer llaves foráneas padre (`1..=20`). |

#### `[preseed]`
| Campo | Tipo | Requerido | Default | Descripción |
| :--- | :--- | :--- | :--- | :--- |
| `tables` | `array<PreseedTable>` | No | `[]` | Lista de tablas a hidratar al crear entorno o rama. |

Cada elemento de `preseed.tables` tiene:
- `name` (`string`, requerido): Nombre de tabla (ej. `"countries"` o `"public.countries"`).
- `limit` (`u64`, opcional, default `100`): Máximo de filas a traer en el pre-llenado.

### Reglas de Validación de `lib.toml`
1. `project.name` no puede estar vacío ni contener espacios.
2. `remote.connection_url` debe iniciar con `postgres://` o `postgresql://` y ser una URL válida.
3. `local.runtime` debe ser `"docker"` en el MVP (cualquier otro valor retorna error explícito indicando soporte futuro).
4. `proxy.listen_addr` debe parsearse como `SocketAddr` válido y su puerto no puede colisionar con `local.port`.
5. `proxy.max_fk_depth` debe estar en el rango `1..=20`.
6. Los nombres en `preseed.tables` no pueden estar vacíos.

---

## 6. Contrato CLI y Experiencia de Credenciales

1. **Banner ASCII:** `lib --help` y `lib -h` muestran `assets/banner.txt` mediante `#[command(before_help = ...)]`. Si `NO_COLOR` está definido, se omite cualquier secuencia ANSI.
2. **Entrega automática:** `lib init` y `lib branch <nombre>` imprimen un bloque copiable con:
   - Rama activa y contenedor Docker.
   - Conexión recomendada vía Proxy LIB (`Host`, `Port`, `Database`, `User`, `Password`, `URI`).
   - Conexión directa al contenedor local (con advertencia de que omite hidratación y `summary-doc`).
3. **Comando `lib credentials` (alias `creds`):**
   - Flags: `--branch <nombre>`, `--format <table|uri|env|json>`, `--direct`.

---

## 7. Arquitectura del Proxy Wire Protocol v3 (`T-2.1`)

El módulo `proxy` (`src/proxy/wire.rs` y `src/proxy/mod.rs`) implementa un proxy TCP asíncrono sobre `tokio::net::TcpListener` compatible con PostgreSQL Wire Protocol v3 (`psql`, `tokio-postgres`, `DBeaver`, ORMs).

### 7.1 Handshake y Autenticación
1. Si el cliente envía `SSLRequest` (`80877103`), el proxy responde `'N'` (sin SSL en loopback local) y espera el `StartupMessage`.
2. Al recibir `StartupMessage` (`196608`), el proxy abre una conexión TCP hacia el PostgreSQL local (`[local]`), reenvía el `StartupMessage` y hace *relay* transparente de la secuencia de autenticación (`AuthenticationOk` / `MD5` / `SASL`, `ParameterStatus`, `BackendKeyData`) hasta `ReadyForQuery ('Z')`.

### 7.2 Ciclo de Mensajes: Simple Query (`'Q'`) vs Extended Query (`'P'/'B'/'E'/'S'`)
- **Simple Query (`'Q'`):**
  1. `QueryInterceptor::before_query` analiza y opcionalmente reescribe el SQL (ej. inyección de `LIMIT N`).
  2. El proxy envía `'Q'` con `rewritten_sql` al PostgreSQL local y acumula los frames del backend hasta `ReadyForQuery ('Z')`.
  3. Si es un `SELECT` válido que devolvió `0` `DataRow ('D')` y sin `ErrorResponse ('E')`, invoca `QueryInterceptor::on_empty_select` (Cache-Miss). Si se hidrataron filas, re-ejecuta `'Q'` en local y devuelve el nuevo resultado al cliente.
  4. Invoca `QueryInterceptor::after_query` para registrar la sentencia en `.lib/state.db` (`query_log`).
- **Extended Query (`'P'` Parse, `'B'` Bind, `'D'` Describe, `'E'` Execute, `'S'` Sync):**
  - El proxy rastrea el SQL del frame `Parse ('P')` (aplicando `before_query` cuando corresponde) y reenvía el pipeline completo hasta `ReadyForQuery ('Z')`, registrando la ejecución en `after_query`.
- **Terminación (`'X'`):** Reenvía `'X'` al PostgreSQL local y cierra ambos sockets ordenadamente.

---

## 8. Modelo de Ramas Locales y Versionado en `.lib/state.db` (`T-3.1`)

### 8.1 Estrategia de Ramas en Docker (`lib branch`)
- Cada rama (`main`, `feat/orders`, etc.) administra su propio contenedor Docker aislado (`lib-<project>-<branch_sanitizado>`) y puerto local asignado incrementalmente (`local.port + offset`), garantizando aislamiento total de datos y esquema.
- Al crear una rama nueva (`lib branch <nombre>`):
  1. Se crea/inicia el contenedor Docker aislado.
  2. Se sincroniza el esquema (`READ ONLY` desde `[remote]`) y se aplican las reglas `[preseed]`.
  3. Se persiste la rama como activa en `branches` y se imprime automáticamente el bloque de credenciales.
- Al cambiar a una rama existente (`lib branch <nombre>`): se activa en `.lib/state.db`, se asegura que su contenedor esté encendido y se imprimen sus credenciales.

### 8.2 Esquema de `query_log` y `commits` en `.lib/state.db`
- `commits (id, branch, message, query_count, created_at)`: snapshots lógicos de sentencias confirmadas en una rama.
- `query_log (id, branch, query_type, raw_sql, tables_json, status, staged, commit_id, created_at)`:
  - `staged = 0, commit_id IS NULL`: cambios pendientes (*untracked/unstaged*) visibles en `lib status`.
  - `staged = 1, commit_id IS NULL`: cambios preparados con `lib add`.
  - `commit_id IS NOT NULL`: cambios confirmados con `lib commit -m "..."`, listos para `lib summary-doc`.

---

## 9. Roadmap Fase 2 (`T-4.3`)
- **`PodmanRuntime`:** Nueva implementación de `ContainerRuntime` (`RuntimeKind::Podman`) sin modificar `cli`, `hydrator` ni `proxy`.
- **`lib push`:** Promoción controlada con `dry-run` y validación de conflictos antes de aplicar scripts de `summary-doc` en ambientes compartidos.
- **`lib merge <branch>`:** Fusión de `commits` de `.lib/state.db` entre ramas locales.
- **Extended Query Cache-Miss & TLS:** Hidratación sobre sentencias preparadas (`Parse`/`Bind`) y soporte TLS en el proxy local.
