use chrono::Utc;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager};
use uuid::Uuid;

pub struct DbState(pub Arc<Mutex<Connection>>);

#[derive(Serialize, Deserialize, Clone)]
pub struct Note {
    pub id: i64,
    pub content: String,
    pub embedding: String,
    pub tags: String,
    pub pinned: bool,
    pub reminder_at: Option<String>,
    pub created_at: String,
    pub updated_at: Option<String>,
    #[serde(default = "default_note_source")]
    pub source: String,
    #[serde(default)]
    pub urls: Vec<NoteUrl>,
}

fn default_note_source() -> String {
    "manual".to_string()
}

#[derive(Serialize, Deserialize, Clone)]
pub struct NoteUrl {
    pub id: i64,
    pub url: String,
    pub title: Option<String>,
    pub created_at: String,
}

#[derive(Deserialize)]
pub struct NoteUrlInput {
    pub url: String,
    pub title: Option<String>,
    pub created_at: Option<String>,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct ChatSession {
    pub id: i64,
    pub title: String,
    pub messages: String,
    pub created_at: String,
    pub updated_at: String,
}

// --- Sincronização Android <-> PC (caixa de entrada do celular) ---
//
// Contrato: POST /memories com {"memories":[{client_id, content, tags,
// created_at}]} responde 200 {"accepted":[{client_id, note_id}]}.
// O client_id (UUID gerado no celular na captura) é a identidade da memória;
// reenvios do mesmo client_id retornam o id já persistido (idempotência).
// Só entra em "accepted" o que foi commitado no SQLite — o Android só apaga
// do aparelho o que está nessa lista (at-least-once + idempotência).

pub const SYNC_PORT_KEY: &str = "sync_port";
pub const SYNC_TOKEN_KEY: &str = "sync_token";
pub const BROWSER_CAPTURE_TOKEN_KEY: &str = "browser_capture_token";
pub const SYNC_DEFAULT_PORT: u16 = 32173;
/// Tamanho máximo do corpo aceito no POST /memories (lote de textos curtos).
const SYNC_MAX_BODY_BYTES: usize = 1024 * 1024;

#[derive(Deserialize)]
struct SyncMemoryInput {
    client_id: Option<String>,
    content: Option<String>,
    tags: Option<String>,
    created_at: Option<String>,
}

#[derive(Deserialize)]
struct SyncBatchRequest {
    memories: Option<Vec<SyncMemoryInput>>,
}

#[derive(Deserialize)]
struct BrowserCaptureRequest {
    client_id: Option<String>,
    content: Option<String>,
    source_title: Option<String>,
    tags: Option<String>,
    urls: Option<Vec<NoteUrlInput>>,
}

#[derive(Serialize)]
struct BrowserCaptureResponse {
    accepted: bool,
    note_id: i64,
}

#[derive(Serialize)]
struct SyncAcceptedItem {
    client_id: String,
    note_id: i64,
}

#[derive(Serialize)]
struct SyncBatchResponse {
    accepted: Vec<SyncAcceptedItem>,
}

const CONFIG_FILE: &str = "memoria_auxiliar_config.json";

fn config_path(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    let dir = app
        .path()
        .app_data_dir()
        .map_err(|error| format!("Nao foi possivel localizar app_data_dir: {error}"))?;

    fs::create_dir_all(&dir)
        .map_err(|error| format!("Nao foi possivel criar diretorio de dados: {error}"))?;

    Ok(dir.join(CONFIG_FILE))
}

fn load_config(app: &tauri::AppHandle) -> HashMap<String, String> {
    let path = match config_path(app) {
        Ok(p) => p,
        Err(_) => return HashMap::new(),
    };

    if !path.exists() {
        return HashMap::new();
    }

    fs::read_to_string(&path)
        .ok()
        .and_then(|content| serde_json::from_str(&content).ok())
        .unwrap_or_default()
}

fn save_config(app: &tauri::AppHandle, config: &HashMap<String, String>) -> Result<(), String> {
    let path = config_path(app)?;
    let content = serde_json::to_string_pretty(config)
        .map_err(|error| format!("Nao foi possivel serializar config: {error}"))?;
    fs::write(&path, content)
        .map_err(|error| format!("Nao foi possivel salvar config: {error}"))?;
    Ok(())
}

#[tauri::command]
fn get_browser_capture_token(app: tauri::AppHandle) -> Result<String, String> {
    let mut config = load_config(&app);
    let token = ensure_browser_capture_token(&mut config);
    save_config(&app, &config)?;
    Ok(token)
}

#[tauri::command]
fn get_config(app: tauri::AppHandle, key: String) -> Result<Option<String>, String> {
    let config = load_config(&app);
    Ok(config.get(&key).cloned())
}

#[tauri::command]
fn set_config(app: tauri::AppHandle, key: String, value: String) -> Result<(), String> {
    let mut config = load_config(&app);
    config.insert(key, value);
    save_config(&app, &config)
}

#[tauri::command]
fn remove_config(app: tauri::AppHandle, key: String) -> Result<(), String> {
    let mut config = load_config(&app);
    config.remove(&key);
    save_config(&app, &config)
}

// Arquivo de configuração dos servidores MCP, na mesma pasta de dados do app.
// Vive ao lado do config.json para sobreviver a reinicializacoes e nao se
// espalhar pelo projeto.
const MCP_CONFIG_FILE: &str = "mcp.json";

// Servidor MCP usado pela consulta a web. Tavily em modo keyless: search e
// extract funcionam sem API key.
const MCP_CONFIG_CONTENT: &str = r#"{
  "mcpServers": {
    "tavily": {
      "command": "cmd",
      "args": ["/c", "npx", "-y", "tavily-mcp@latest"]
    }
  }
}"#;

fn mcp_config_path(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    let dir = app
        .path()
        .app_data_dir()
        .map_err(|error| format!("Nao foi possivel localizar app_data_dir: {error}"))?;

    fs::create_dir_all(&dir)
        .map_err(|error| format!("Nao foi possivel criar diretorio de dados: {error}"))?;

    Ok(dir.join(MCP_CONFIG_FILE))
}

/// Cria o arquivo MCP se ainda nao existir e devolve o caminho absoluto.
///
/// O llama-server so expõe /tools quando e iniciado com --mcp-servers-config;
/// sem isso ele responde HTTP 403 e a consulta a web fica indisponivel.
#[tauri::command]
fn ensure_mcp_config(app: tauri::AppHandle) -> Result<String, String> {
    let path = mcp_config_path(&app)?;

    if !path.exists() {
        fs::write(&path, MCP_CONFIG_CONTENT)
            .map_err(|error| format!("Nao foi possivel criar o arquivo MCP: {error}"))?;
    }

    Ok(path.to_string_lossy().to_string())
}

fn database_path(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    let dir = app
        .path()
        .app_data_dir()
        .map_err(|error| format!("Nao foi possivel localizar app_data_dir: {error}"))?;

    fs::create_dir_all(&dir)
        .map_err(|error| format!("Nao foi possivel criar diretorio de dados: {error}"))?;

    Ok(dir.join("memoria_auxiliar.sqlite"))
}

fn ensure_note_metadata_schema(connection: &Connection) -> Result<(), String> {
    // Notas antigas recebem origem manual; nenhum conteúdo ou embedding é reescrito.
    let columns = {
        let mut statement = connection
            .prepare("PRAGMA table_info(notes)")
            .map_err(|error| format!("Nao foi possivel inspecionar a tabela de notas: {error}"))?;
        let rows = statement
            .query_map([], |row| row.get::<_, String>(1))
            .map_err(|error| format!("Nao foi possivel ler colunas das notas: {error}"))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|error| format!("Nao foi possivel ler colunas das notas: {error}"))?
    };
    if !columns.iter().any(|column| column == "source") {
        connection
            .execute(
                "ALTER TABLE notes ADD COLUMN source TEXT NOT NULL DEFAULT 'manual'",
                [],
            )
            .map_err(|error| format!("Nao foi possivel adicionar origem às notas: {error}"))?;
    }
    connection
        .execute_batch(
            "CREATE TABLE IF NOT EXISTS note_urls (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                note_id INTEGER NOT NULL,
                url TEXT NOT NULL,
                title TEXT,
                created_at TEXT NOT NULL,
                FOREIGN KEY(note_id) REFERENCES notes(id) ON DELETE CASCADE,
                UNIQUE(note_id, url)
            );
            CREATE INDEX IF NOT EXISTS idx_note_urls_note_id ON note_urls(note_id);",
        )
        .map_err(|error| format!("Nao foi possivel inicializar referencias de notas: {error}"))?;
    Ok(())
}

fn open_and_migrate_database(app: &tauri::AppHandle) -> Result<Connection, String> {
    let path = database_path(app)?;
    let connection = Connection::open(path)
        .map_err(|error| format!("Nao foi possivel abrir o SQLite: {error}"))?;

    connection
        .execute_batch(
            "
            PRAGMA foreign_keys = ON;
            CREATE TABLE IF NOT EXISTS notes (
                id INTEGER PRIMARY KEY,
                content TEXT NOT NULL,
                embedding TEXT NOT NULL,
                tags TEXT DEFAULT '',
                pinned INTEGER DEFAULT 0,
                reminder_at TEXT,
                created_at TEXT,
                updated_at TEXT,
                source TEXT NOT NULL DEFAULT 'manual'
            );
            CREATE TABLE IF NOT EXISTS embedding_cache (
                hash TEXT PRIMARY KEY,
                embedding TEXT NOT NULL,
                model_name TEXT NOT NULL DEFAULT '',
                dimensions INTEGER NOT NULL DEFAULT 0,
                normalization TEXT NOT NULL DEFAULT '',
                version TEXT NOT NULL DEFAULT '',
                created_at TEXT
            );

            CREATE TABLE IF NOT EXISTS embedding_profile (
                id INTEGER PRIMARY KEY CHECK (id = 1),
                model_name TEXT NOT NULL,
                dimensions INTEGER NOT NULL,
                normalization TEXT NOT NULL,
                version TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS chat_history (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                title TEXT NOT NULL,
                messages TEXT NOT NULL,
                created_at TEXT,
                updated_at TEXT
            );
            ",
        )
        .map_err(|error| format!("Nao foi possivel inicializar o banco: {error}"))?;

    // Migrations for existing databases
    ensure_note_metadata_schema(&connection)?;
    let _ = connection.execute("ALTER TABLE notes ADD COLUMN tags TEXT DEFAULT ''", []);
    let _ = connection.execute("ALTER TABLE notes ADD COLUMN pinned INTEGER DEFAULT 0", []);
    let _ = connection.execute("ALTER TABLE notes ADD COLUMN reminder_at TEXT", []);
    let _ = connection.execute("ALTER TABLE notes ADD COLUMN updated_at TEXT", []);
    // client_id: identidade da memória criada no celular (UUID gerado na
    // captura). Nullable para não afetar notas antigas nem as criadas no PC;
    // o índice único garante a idempotência dos reenvios. Sem origin,
    // device_id ou status: depois de gravada, é só uma nota.
    let _ = connection.execute("ALTER TABLE notes ADD COLUMN client_id TEXT", []);
    let _ = connection.execute(
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_notes_client_id ON notes(client_id)",
        [],
    );

    connection
        .execute_batch("PRAGMA foreign_keys = ON;")
        .map_err(|error| format!("Nao foi possivel ativar foreign keys: {error}"))?;
    ensure_embedding_cache_schema(&connection)?;

    Ok(connection)
}

/// O cache de embeddings é atrelado ao perfil (modelo, dimensão, normalização,
/// versão). Bases antigas, sem esses metadados, são recriadas: o cache é
/// descartável por definição e não vale migrar vetores obsoletos.
fn ensure_embedding_cache_schema(connection: &Connection) -> Result<(), String> {
    let has_profile_columns = {
        let mut statement = connection
            .prepare("PRAGMA table_info(embedding_cache)")
            .map_err(|error| {
                format!("Nao foi possivel inspecionar o cache de embeddings: {error}")
            })?;
        let rows = statement
            .query_map([], |row| row.get::<_, String>(1))
            .map_err(|error| {
                format!("Nao foi possivel inspecionar o cache de embeddings: {error}")
            })?;
        let names = rows.collect::<Result<Vec<_>, _>>().map_err(|error| {
            format!("Nao foi possivel inspecionar o cache de embeddings: {error}")
        })?;
        names.iter().any(|name| name == "version")
    };

    if has_profile_columns {
        return Ok(());
    }

    connection
        .execute_batch(
            "
            DROP TABLE IF EXISTS embedding_cache;

            CREATE TABLE embedding_cache (
                hash TEXT PRIMARY KEY,
                embedding TEXT NOT NULL,
                model_name TEXT NOT NULL DEFAULT '',
                dimensions INTEGER NOT NULL DEFAULT 0,
                normalization TEXT NOT NULL DEFAULT '',
                version TEXT NOT NULL DEFAULT '',
                created_at TEXT
            );
            ",
        )
        .map_err(|error| format!("Nao foi possivel recriar o cache de embeddings: {error}"))
}

/// Registra o perfil de embeddings ativo.
///
/// Se o perfil mudou desde a última execução, o cache e os vetores das notas
/// são invalidados, evitando comparar espaços vetoriais diferentes.
#[tauri::command]
fn sync_embedding_profile(
    state: tauri::State<DbState>,
    model_name: String,
    dimensions: i64,
    normalization: String,
    version: String,
) -> Result<bool, String> {
    let conn = state.0.lock().map_err(|e| e.to_string())?;

    let current: Option<(String, i64, String, String)> = conn
        .query_row(
            "SELECT model_name, dimensions, normalization, version FROM embedding_profile WHERE id = 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .ok();

    let matches = current
        .as_ref()
        .map(|(model, dims, norm, current_version)| {
            model == &model_name
                && *dims == dimensions
                && norm == &normalization
                && current_version == &version
        })
        .unwrap_or(false);

    if matches {
        return Ok(false);
    }

    conn.execute("DELETE FROM embedding_cache", [])
        .map_err(|error| format!("Nao foi possivel limpar o cache de embeddings: {error}"))?;
    conn.execute("UPDATE notes SET embedding = '[]'", [])
        .map_err(|error| format!("Nao foi possivel invalidar os embeddings das notas: {error}"))?;

    let now = Utc::now().to_rfc3339();
    conn.execute(
        "INSERT INTO embedding_profile (id, model_name, dimensions, normalization, version, updated_at)
         VALUES (1, ?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(id) DO UPDATE SET
            model_name = excluded.model_name,
            dimensions = excluded.dimensions,
            normalization = excluded.normalization,
            version = excluded.version,
            updated_at = excluded.updated_at",
        params![model_name, dimensions, normalization, version, now],
    )
    .map_err(|error| format!("Nao foi possivel salvar o perfil de embeddings: {error}"))?;

    Ok(true)
}

#[tauri::command]
fn get_embedding_profile(
    state: tauri::State<DbState>,
) -> Result<Option<(String, i64, String, String, String)>, String> {
    let conn = state.0.lock().map_err(|e| e.to_string())?;

    Ok(conn
        .query_row(
            "SELECT model_name, dimensions, normalization, version, updated_at FROM embedding_profile WHERE id = 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
        )
        .ok())
}

fn insert_note_urls(
    conn: &Connection,
    note_id: i64,
    urls: &[NoteUrlInput],
) -> Result<Vec<NoteUrl>, String> {
    for item in urls {
        let url = item.url.trim();
        if url.is_empty() {
            continue;
        }
        if !(url.starts_with("http://") || url.starts_with("https://"))
            || url.chars().any(char::is_whitespace)
        {
            return Err(format!("URL invalida: {url}"));
        }
        let created_at = item
            .created_at
            .clone()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| Utc::now().to_rfc3339());
        conn.execute(
            "INSERT INTO note_urls (note_id, url, title, created_at) VALUES (?1, ?2, ?3, ?4) ON CONFLICT(note_id, url) DO UPDATE SET title = COALESCE(excluded.title, note_urls.title)",
            params![note_id, url, item.title.as_deref().map(str::trim).filter(|v| !v.is_empty()), created_at],
        )
        .map_err(|error| format!("Nao foi possivel salvar URL da nota: {error}"))?;
    }
    load_note_urls(conn, note_id)
}

fn load_note_urls(conn: &Connection, note_id: i64) -> Result<Vec<NoteUrl>, String> {
    let mut statement = conn
        .prepare("SELECT id, url, title, created_at FROM note_urls WHERE note_id = ?1 ORDER BY id")
        .map_err(|error| format!("Nao foi possivel preparar URLs da nota: {error}"))?;
    let rows = statement
        .query_map(params![note_id], |row| {
            Ok(NoteUrl {
                id: row.get(0)?,
                url: row.get(1)?,
                title: row.get(2)?,
                created_at: row.get(3)?,
            })
        })
        .map_err(|error| format!("Nao foi possivel consultar URLs da nota: {error}"))?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|error| format!("Nao foi possivel ler URLs da nota: {error}"))
}

#[tauri::command]
fn save_note(
    state: tauri::State<DbState>,
    content: String,
    embedding: String,
    tags: Option<String>,
    pinned: Option<bool>,
    reminder_at: Option<String>,
    source: Option<String>,
    urls: Option<Vec<NoteUrlInput>>,
) -> Result<Note, String> {
    let mut conn = state.0.lock().map_err(|e| e.to_string())?;
    let tx = conn
        .transaction()
        .map_err(|e| format!("Nao foi possivel iniciar transacao: {e}"))?;
    let created_at = Utc::now().to_rfc3339();
    let tags_val = tags.unwrap_or_default();
    let pinned_val = if pinned.unwrap_or(false) { 1 } else { 0 };
    let source_val = source
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(default_note_source);
    tx.execute("INSERT INTO notes (content, embedding, tags, pinned, reminder_at, created_at, updated_at, source) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![content, embedding, tags_val, pinned_val, reminder_at, created_at, created_at, source_val])
        .map_err(|error| format!("Nao foi possivel salvar a nota: {error}"))?;
    let id = tx.last_insert_rowid();
    let saved_urls = insert_note_urls(&tx, id, &urls.unwrap_or_default())?;
    tx.commit()
        .map_err(|e| format!("Nao foi possivel confirmar nota: {e}"))?;
    Ok(Note {
        id,
        content,
        embedding,
        tags: tags_val,
        pinned: pinned_val == 1,
        reminder_at,
        created_at: created_at.clone(),
        updated_at: Some(created_at),
        source: source_val,
        urls: saved_urls,
    })
}

/// Insere uma memória vinda do celular de forma idempotente.
///
/// Retorna `(rowid, inserida)`: o rowid da nota (novo ou já existente para o
/// mesmo client_id) e se houve inserção real. Reenvios idempotentes retornam
/// `inserida = false` — o chamador pode usá-lo para decidir se precisa
/// notificar a interface (não há nota nova para mostrar).
/// Cada chamada auto-commita: sem transação de lote. Se o PC cair no meio de
/// um lote, o Android reenvia tudo e os itens já gravados respondem "já
/// existia" — o ACK por item (não por lote) dispensa a transação.
///
/// embedding entra como '[]' (o createNote do frontend já tolera nota sem
/// embedding e o reindexService cobre o preenchimento posterior); o celular
/// nunca espera o BGE-M3 para receber o ACK.
fn insert_synced_note(
    conn: &Connection,
    client_id: &str,
    content: &str,
    tags: &str,
    created_at: &str,
) -> Result<(i64, bool), String> {
    if let Ok(existing) = conn.query_row(
        "SELECT id FROM notes WHERE client_id = ?1",
        params![client_id],
        |row| row.get::<_, i64>(0),
    ) {
        return Ok((existing, false));
    }

    conn.execute(
        "INSERT INTO notes (content, embedding, tags, pinned, reminder_at, created_at, updated_at, client_id, source)
         VALUES (?1, '[]', ?2, 0, NULL, ?3, ?3, ?4, 'android')",
        params![content, tags, created_at, client_id],
    )
    .map_err(|error| format!("Nao foi possivel salvar memoria sincronizada: {error}"))?;

    Ok((conn.last_insert_rowid(), true))
}

fn insert_browser_capture(
    conn: &mut Connection,
    request: BrowserCaptureRequest,
) -> Result<(i64, bool), String> {
    let client_id = request.client_id.unwrap_or_default().trim().to_string();
    if Uuid::parse_str(&client_id).is_err() {
        return Err("client_id deve ser um UUID valido".to_string());
    }

    if let Ok(existing) = conn.query_row(
        "SELECT id FROM notes WHERE client_id = ?1",
        params![client_id],
        |row| row.get::<_, i64>(0),
    ) {
        return Ok((existing, false));
    }

    let source_title = request.source_title.unwrap_or_default().trim().to_string();
    let content = request.content.unwrap_or_default().trim().to_string();
    let content = if content.is_empty() {
        source_title.clone()
    } else {
        content
    };
    if content.chars().count() < 3 {
        return Err("O conteudo precisa ter ao menos 3 caracteres".to_string());
    }
    if content.chars().count() > 5000 {
        return Err("O conteudo excede 5000 caracteres".to_string());
    }

    let mut urls = request.urls.unwrap_or_default();
    if urls.is_empty() {
        return Err("A captura precisa conter ao menos uma URL".to_string());
    }
    if urls.len() == 1
        && urls[0].title.as_deref().unwrap_or("").trim().is_empty()
        && !source_title.is_empty()
    {
        urls[0].title = Some(source_title);
    }

    let tags = request.tags.unwrap_or_default().trim().to_string();
    let created_at = Utc::now().to_rfc3339();
    let tx = conn
        .transaction()
        .map_err(|e| format!("Nao foi possivel iniciar captura: {e}"))?;
    tx.execute(
        "INSERT INTO notes (content, embedding, tags, pinned, reminder_at, created_at, updated_at, client_id, source) VALUES (?1, '[]', ?2, 0, NULL, ?3, ?3, ?4, 'browser')",
        params![content, tags, created_at, client_id],
    ).map_err(|error| format!("Nao foi possivel salvar captura do navegador: {error}"))?;
    let note_id = tx.last_insert_rowid();
    insert_note_urls(&tx, note_id, &urls)?;
    tx.commit()
        .map_err(|e| format!("Nao foi possivel confirmar captura: {e}"))?;
    Ok((note_id, true))
}

/// Valida e persiste um lote já desserializado. Itens inválidos (client_id
/// vazio, conteúdo vazio) são ignorados sem abortar o resto — falha parcial
/// mantém no celular só o que não foi aceito.
///
/// Retorna `(accepted, inseridas)`: os itens para o ACK e quantas notas foram
/// inseridas de verdade (excluindo reenvios idempotentes). Só o que passou
/// pelo INSERT entra em `accepted`: o chamador HTTP responde 200 apenas
/// depois desta função retornar, então nada na resposta mente sobre a
/// persistência.
fn handle_sync_batch(
    conn: &Connection,
    items: Vec<SyncMemoryInput>,
) -> (Vec<SyncAcceptedItem>, usize) {
    let mut accepted = Vec::new();
    let mut inserted = 0usize;
    for item in items {
        let client_id = item.client_id.unwrap_or_default().trim().to_string();
        let content = item.content.unwrap_or_default().trim().to_string();
        if client_id.is_empty() || content.is_empty() {
            continue;
        }
        let tags = item.tags.unwrap_or_default().trim().to_string();
        let created_at = item
            .created_at
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| Utc::now().to_rfc3339());
        match insert_synced_note(conn, &client_id, &content, &tags, &created_at) {
            Ok((note_id, true)) => {
                inserted += 1;
                accepted.push(SyncAcceptedItem { client_id, note_id })
            }
            Ok((note_id, false)) => accepted.push(SyncAcceptedItem { client_id, note_id }),
            Err(_) => continue,
        }
    }
    (accepted, inserted)
}

/// Credencial independente da sincronização Android, usada apenas pelo endpoint local do navegador.
fn ensure_browser_capture_token(config: &mut HashMap<String, String>) -> String {
    if let Some(token) = config.get(BROWSER_CAPTURE_TOKEN_KEY) {
        if !token.trim().is_empty() {
            return token.clone();
        }
    }
    let token = Uuid::new_v4().simple().to_string();
    config.insert(BROWSER_CAPTURE_TOKEN_KEY.to_string(), token.clone());
    token
}

/// Token de sincronização: usa o configurado (sync_token) ou gera um UUID v4
/// criptograficamente aleatório na primeira execução e persiste. O token é
/// enviado em HTTP puro: use a sincronização somente em uma rede local confiável.
fn ensure_sync_token(config: &mut HashMap<String, String>) -> String {
    if let Some(token) = config.get(SYNC_TOKEN_KEY) {
        if !token.trim().is_empty() {
            return token.clone();
        }
    }
    // UUID v4 usa aleatoriedade criptográfica do sistema operacional.
    // O token antigo baseado em horário + PID era previsível.
    let token = Uuid::new_v4().simple().to_string();
    config.insert(SYNC_TOKEN_KEY.to_string(), token.clone());
    token
}

fn sync_port_for(config: &HashMap<String, String>) -> u16 {
    config
        .get(SYNC_PORT_KEY)
        .and_then(|value| value.trim().parse::<u16>().ok())
        .unwrap_or(SYNC_DEFAULT_PORT)
}

fn browser_capture_response(status: &str, body: &str) -> Vec<u8> {
    format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Allow-Methods: POST, OPTIONS\r\nAccess-Control-Allow-Headers: Authorization, Content-Type\r\nAccess-Control-Allow-Private-Network: true\r\nAccess-Control-Max-Age: 600\r\nVary: Origin\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(), body
    )
    .into_bytes()
}

fn sync_response(status: &str, body: &str) -> Vec<u8> {
    format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    )
    .into_bytes()
}

fn read_sync_request(
    stream: &mut std::net::TcpStream,
) -> Option<(String, HashMap<String, String>, Vec<u8>)> {
    // Uma conexão incompleta não pode manter a thread de sincronização presa
    // indefinidamente. O limite de cabeçalhos e de corpo também é aplicado.
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok()?;

    const MAX_HEADER_BYTES: usize = 8 * 1024;
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];

    loop {
        if buffer.len() > MAX_HEADER_BYTES {
            return None;
        }
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                buffer.extend_from_slice(&chunk[..n]);
                if let Some(end) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
                    if end > MAX_HEADER_BYTES {
                        return None;
                    }
                    break;
                }
            }
            Err(_) => return None,
        }
    }

    let header_end = buffer.windows(4).position(|w| w == b"\r\n\r\n")?;
    if header_end > MAX_HEADER_BYTES {
        return None;
    }

    let header_text = std::str::from_utf8(&buffer[..header_end]).ok()?;
    let mut lines = header_text.lines();
    let request_line = lines.next()?.to_string();
    let mut request_parts = request_line.split_whitespace();
    let method = request_parts.next()?;
    let path = request_parts.next()?;
    let version = request_parts.next()?;
    if request_parts.next().is_some()
        || !matches!(version, "HTTP/1.0" | "HTTP/1.1")
        || !path.starts_with('/')
        || method.is_empty()
    {
        return None;
    }

    let mut headers = HashMap::new();
    for line in lines {
        let (name, value) = line.split_once(':')?;
        let name = name.trim().to_ascii_lowercase();
        if name.is_empty()
            || !name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            || headers.contains_key(&name)
        {
            return None;
        }
        headers.insert(name, value.trim().to_string());
    }

    // O servidor implementa somente Content-Length; rejeita transferências
    // chunked e comprimentos inválidos em vez de interpretar parcialmente.
    if headers.contains_key("transfer-encoding") {
        return None;
    }
    let content_length = match headers.get("content-length") {
        Some(value) => value.parse::<usize>().ok()?,
        None => 0,
    };
    if content_length > SYNC_MAX_BODY_BYTES {
        return None;
    }

    let mut body = buffer[header_end + 4..].to_vec();
    if body.len() > content_length {
        return None;
    }
    while body.len() < content_length {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                body.extend_from_slice(&chunk[..n]);
                if body.len() > content_length {
                    return None;
                }
            }
            Err(_) => return None,
        }
    }
    if body.len() != content_length {
        return None;
    }

    Some((request_line, headers, body))
}

/// Nome do evento Tauri emitido quando o sync insere notas novas. O frontend
/// escuta e recarrega a lista — sem polling, sem mudar o contrato /memories.
pub const SYNC_UPDATED_EVENT: &str = "memories-updated";

/// Callback de notificação da interface, compartilhável entre threads.
/// Em produção é o `app.emit`; em testes, um contador observável.
pub type SyncNotifier = Arc<dyn Fn(usize) + Send + Sync>;

fn is_loopback_peer(peer_addr: &std::net::SocketAddr) -> bool {
    peer_addr.ip().is_loopback()
}

fn handle_sync_connection(
    mut stream: std::net::TcpStream,
    peer_addr: std::net::SocketAddr,
    db: &Arc<Mutex<Connection>>,
    token: &str,
    browser_token: &str,
    notify_new_notes: &SyncNotifier,
) {
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let response = match read_sync_request(&mut stream) {
        Some((request_line, headers, body)) => {
            let mut parts = request_line.split_whitespace();
            let method = parts.next().unwrap_or_default();
            let path = parts.next().unwrap_or_default();
            let authorization = headers
                .get("authorization")
                .and_then(|value| value.strip_prefix("Bearer "))
                .map(str::trim)
                .unwrap_or_default();

            if path == "/capture" {
                if !is_loopback_peer(&peer_addr) {
                    browser_capture_response("403 Forbidden", r#"{"error":"loopback only"}"#)
                } else if method == "OPTIONS" {
                    browser_capture_response("204 No Content", "")
                } else if method != "POST" {
                    browser_capture_response(
                        "405 Method Not Allowed",
                        r#"{"error":"method not allowed"}"#,
                    )
                } else if authorization != browser_token {
                    browser_capture_response("401 Unauthorized", r#"{"error":"unauthorized"}"#)
                } else {
                    match serde_json::from_slice::<BrowserCaptureRequest>(&body) {
                        Ok(request) => match db.lock() {
                            Ok(mut conn) => match insert_browser_capture(&mut conn, request) {
                                Ok((note_id, inserted)) => {
                                    if inserted {
                                        notify_new_notes(1);
                                    }
                                    let body = serde_json::to_string(&BrowserCaptureResponse {
                                        accepted: true,
                                        note_id,
                                    })
                                    .unwrap_or_else(|_| {
                                        r#"{"accepted":false,"note_id":0}"#.to_string()
                                    });
                                    browser_capture_response("200 OK", &body)
                                }
                                Err(error) => {
                                    let body = serde_json::json!({ "error": error }).to_string();
                                    browser_capture_response("400 Bad Request", &body)
                                }
                            },
                            Err(_) => browser_capture_response(
                                "503 Service Unavailable",
                                r#"{"error":"database busy"}"#,
                            ),
                        },
                        Err(_) => browser_capture_response(
                            "400 Bad Request",
                            r#"{"error":"invalid body"}"#,
                        ),
                    }
                }
            } else {
                let authorized = authorization == token;
                if !authorized {
                    sync_response("401 Unauthorized", r#"{"error":"unauthorized"}"#)
                } else if method == "GET" && path == "/health" {
                    sync_response("200 OK", r#"{"ok":true}"#)
                } else if method == "POST" && path == "/memories" {
                    let items: Option<Vec<SyncMemoryInput>> =
                        serde_json::from_slice::<SyncBatchRequest>(&body)
                            .ok()
                            .and_then(|req| req.memories);
                    match items {
                        Some(items) => match db.lock() {
                            Ok(conn) => {
                                let (accepted, inserted) = handle_sync_batch(&conn, items);
                                if inserted > 0 {
                                    notify_new_notes(inserted);
                                }
                                let body = serde_json::to_string(&SyncBatchResponse { accepted })
                                    .unwrap_or_else(|_| r#"{"accepted":[]}"#.to_string());
                                sync_response("200 OK", &body)
                            }
                            Err(_) => sync_response(
                                "503 Service Unavailable",
                                r#"{"error":"database busy"}"#,
                            ),
                        },
                        None => sync_response("400 Bad Request", r#"{"error":"invalid body"}"#),
                    }
                } else {
                    sync_response("404 Not Found", r#"{"error":"not found"}"#)
                }
            }
        }
        None => sync_response("400 Bad Request", r#"{"error":"invalid request"}"#),
    };
    let _ = stream.write_all(&response);
}

/// Servidor HTTP de sincronização: std::net puro, sem framework HTTP novo.
///
/// Por que sem biblioteca (reqwest já existe, mas é cliente; nada no
/// Cargo.toml serve HTTP): o contrato é um POST + um GET com Bearer. Um
/// framework (axum/actix) traria um runtime async só para isso — o projeto
/// já usa thread dedicada + TcpListener para os llama-servers, então o
/// padrão é este. Conexões sequenciais: o único cliente é o celular do
/// próprio usuário, sem concorrência real.
///
/// Roda em thread dedicada com a conexão compartilhada (DbState agora é
/// Arc<Mutex<...>>) e um clone do AppHandle para emitir `memories-updated`.
/// AppHandle é Send + Sync por desenho do Tauri (padrão já usado no monorepo:
/// comfyui-scanner e midi_mp3_converter emitem de threads de trabalho).
/// Limitação consciente: sync funciona com o app desktop aberto.
fn spawn_sync_server(
    db: Arc<Mutex<Connection>>,
    port: u16,
    token: String,
    browser_token: String,
    app: AppHandle,
) {
    thread::spawn(move || {
        let listener = match bind_sync_listener(port) {
            Ok(listener) => listener,
            Err(error) => {
                eprintln!("[sync] nao foi possivel escutar na porta {port}: {error}");
                return;
            }
        };
        println!("[sync] servidor de sincronizacao escutando em 0.0.0.0:{port}");
        let notify: SyncNotifier = Arc::new(move |inserted: usize| {
            let _ = app.emit(SYNC_UPDATED_EVENT, inserted);
        });
        serve_sync_connections(listener, &db, &token, &browser_token, &notify);
    });
}

fn bind_sync_listener(port: u16) -> std::io::Result<TcpListener> {
    TcpListener::bind(("0.0.0.0", port))
}

fn serve_sync_connections(
    listener: TcpListener,
    db: &Arc<Mutex<Connection>>,
    token: &str,
    browser_token: &str,
    notify_new_notes: &SyncNotifier,
) {
    for stream in listener.incoming() {
        match stream {
            Ok(stream) => {
                let peer_addr = stream
                    .peer_addr()
                    .unwrap_or_else(|_| "0.0.0.0:0".parse().unwrap());
                handle_sync_connection(
                    stream,
                    peer_addr,
                    db,
                    token,
                    browser_token,
                    notify_new_notes,
                );
            }
            Err(error) => eprintln!("[sync] erro de conexao: {error}"),
        }
    }
}

#[tauri::command]
fn list_notes(state: tauri::State<DbState>) -> Result<Vec<Note>, String> {
    let conn = state.0.lock().map_err(|e| e.to_string())?;
    let mut statement = conn
        .prepare(
            "SELECT id, content, embedding, COALESCE(tags, ''), COALESCE(pinned, 0), reminder_at, created_at, updated_at, COALESCE(source, 'manual')
             FROM notes ORDER BY pinned DESC, id DESC",
        )
        .map_err(|error| format!("Nao foi possivel preparar consulta: {error}"))?;

    let notes = statement
        .query_map([], |row| {
            let pinned_int: i64 = row.get(4)?;
            Ok(Note {
                id: row.get(0)?,
                content: row.get(1)?,
                embedding: row.get(2)?,
                tags: row.get(3)?,
                pinned: pinned_int != 0,
                reminder_at: row.get(5)?,
                created_at: row.get(6)?,
                updated_at: row.get(7)?,
                source: row.get(8)?,
                urls: Vec::new(),
            })
        })
        .map_err(|error| format!("Nao foi possivel listar notas: {error}"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| format!("Nao foi possivel ler notas: {error}"))?;

    let mut notes = notes;
    for note in &mut notes {
        note.urls = load_note_urls(&conn, note.id)?;
    }
    Ok(notes)
}

fn search_notes_text_in_db(
    conn: &Connection,
    query: &str,
    limit: usize,
) -> Result<Vec<Note>, String> {
    let search_pattern = format!("%{}%", query.trim().to_lowercase());
    let max_results = limit as i64;

    let mut statement = conn
        .prepare(
            "SELECT n.id, n.content, n.embedding, COALESCE(n.tags, ''), COALESCE(n.pinned, 0), n.reminder_at, n.created_at, n.updated_at, COALESCE(n.source, 'manual')
             FROM notes n
             WHERE LOWER(n.content) LIKE ?1 OR LOWER(n.tags) LIKE ?1
                OR EXISTS (SELECT 1 FROM note_urls u WHERE u.note_id = n.id AND (LOWER(u.url) LIKE ?1 OR LOWER(COALESCE(u.title, '')) LIKE ?1))
             ORDER BY n.pinned DESC, n.id DESC LIMIT ?2",
        )
        .map_err(|error| format!("Nao foi possivel preparar busca por texto: {error}"))?;

    let notes = statement
        .query_map(params![search_pattern, max_results], |row| {
            let pinned_int: i64 = row.get(4)?;
            Ok(Note {
                id: row.get(0)?,
                content: row.get(1)?,
                embedding: row.get(2)?,
                tags: row.get(3)?,
                pinned: pinned_int != 0,
                reminder_at: row.get(5)?,
                created_at: row.get(6)?,
                updated_at: row.get(7)?,
                source: row.get(8)?,
                urls: Vec::new(),
            })
        })
        .map_err(|error| format!("Nao foi possivel executar busca por texto: {error}"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| format!("Nao foi possivel ler resultados: {error}"))?;

    let mut notes = notes;
    for note in &mut notes {
        note.urls = load_note_urls(conn, note.id)?;
    }
    Ok(notes)
}

#[tauri::command]
fn search_notes_text(
    state: tauri::State<DbState>,
    query: String,
    limit: Option<usize>,
) -> Result<Vec<Note>, String> {
    let conn = state.0.lock().map_err(|e| e.to_string())?;
    search_notes_text_in_db(&conn, &query, limit.unwrap_or(20))
}
/// Remove a entrada de cache de uma nota excluída, mas apenas quando ela não é
/// mais referenciada por nenhuma nota existente.
///
/// `cache_key` é opcional por decisão: sem ele a limpeza não acontece (no-op),
/// preferível a remover uma entrada que ainda possa ser reutilizada. Como a
/// chave de cache deriva do conteúdo, notas com conteúdo idêntico compartilham a
/// mesma entrada — por isso conferimos o conteúdo antes de apagar.
fn prune_orphan_cache_entry(
    conn: &Connection,
    cache_key: Option<String>,
    content: &str,
) -> Result<(), String> {
    let Some(cache_key) = cache_key else {
        return Ok(());
    };

    let remaining: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM notes WHERE content = ?1",
            params![content],
            |row| row.get(0),
        )
        .map_err(|error| format!("Nao foi possivel verificar o cache de embeddings: {error}"))?;

    if remaining > 0 {
        return Ok(());
    }

    conn.execute(
        "DELETE FROM embedding_cache WHERE hash = ?1",
        params![cache_key],
    )
    .map_err(|error| format!("Nao foi possivel limpar cache de embeddings orfao: {error}"))?;

    Ok(())
}

#[tauri::command]
fn delete_note(
    state: tauri::State<DbState>,
    id: i64,
    cache_key: Option<String>,
) -> Result<(), String> {
    let conn = state.0.lock().map_err(|e| e.to_string())?;

    // Conteudo e necessario para decidir se a entrada de cache ainda e usada.
    let content: Option<String> = conn
        .query_row(
            "SELECT content FROM notes WHERE id = ?1",
            params![id],
            |row| row.get(0),
        )
        .ok();

    conn.execute("DELETE FROM notes WHERE id = ?1", params![id])
        .map_err(|error| format!("Nao foi possivel excluir a nota: {error}"))?;

    if let Some(content) = content {
        prune_orphan_cache_entry(&conn, cache_key, &content)?;
    }

    Ok(())
}

#[tauri::command]
fn update_note(
    state: tauri::State<DbState>,
    id: i64,
    content: String,
    embedding: String,
    tags: Option<String>,
    pinned: Option<bool>,
    reminder_at: Option<String>,
    urls: Option<Vec<NoteUrlInput>>,
) -> Result<(), String> {
    let mut conn = state.0.lock().map_err(|e| e.to_string())?;
    let tx = conn
        .transaction()
        .map_err(|e| format!("Nao foi possivel iniciar transacao: {e}"))?;
    let updated_at = Utc::now().to_rfc3339();
    let tags_val = tags.unwrap_or_default();
    let pinned_val = if pinned.unwrap_or(false) { 1 } else { 0 };

    tx.execute("UPDATE notes SET content = ?1, embedding = ?2, tags = ?3, pinned = ?4, reminder_at = ?5, updated_at = ?6 WHERE id = ?7",
        params![content, embedding, tags_val, pinned_val, reminder_at, updated_at, id])
        .map_err(|error| format!("Nao foi possivel atualizar a nota: {error}"))?;
    if let Some(urls) = urls {
        tx.execute("DELETE FROM note_urls WHERE note_id = ?1", params![id])
            .map_err(|e| format!("Nao foi possivel substituir URLs da nota: {e}"))?;
        insert_note_urls(&tx, id, &urls)?;
    }
    tx.commit()
        .map_err(|e| format!("Nao foi possivel confirmar atualizacao: {e}"))?;
    Ok(())
}

#[tauri::command]
fn toggle_pin_note(state: tauri::State<DbState>, id: i64) -> Result<bool, String> {
    let conn = state.0.lock().map_err(|e| e.to_string())?;
    let mut stmt = conn
        .prepare("SELECT COALESCE(pinned, 0) FROM notes WHERE id = ?1")
        .map_err(|e| e.to_string())?;
    let current_pinned: i64 = stmt
        .query_row(params![id], |row| row.get(0))
        .map_err(|e| e.to_string())?;

    let new_pinned = if current_pinned == 0 { 1 } else { 0 };
    conn.execute(
        "UPDATE notes SET pinned = ?1 WHERE id = ?2",
        params![new_pinned, id],
    )
    .map_err(|e| e.to_string())?;

    Ok(new_pinned == 1)
}

#[tauri::command]
fn delete_all_notes(state: tauri::State<DbState>) -> Result<(), String> {
    let conn = state.0.lock().map_err(|e| e.to_string())?;
    conn.execute("DELETE FROM notes", [])
        .map_err(|error| format!("Nao foi possivel excluir todas as notas: {error}"))?;
    conn.execute("DELETE FROM embedding_cache", [])
        .map_err(|error| format!("Nao foi possivel limpar cache: {error}"))?;
    Ok(())
}

#[tauri::command]
fn export_notes_json(state: tauri::State<DbState>) -> Result<String, String> {
    let notes = list_notes(state)?;
    serde_json::to_string_pretty(&notes)
        .map_err(|error| format!("Nao foi possivel exportar notas: {error}"))
}

#[tauri::command]
fn import_notes_json(state: tauri::State<DbState>, json_data: String) -> Result<usize, String> {
    let notes: Vec<Note> = serde_json::from_str(&json_data)
        .map_err(|error| format!("JSON de importação inválido: {error}"))?;

    let mut conn = state.0.lock().map_err(|e| e.to_string())?;
    let tx = conn
        .transaction()
        .map_err(|e| format!("Nao foi possivel iniciar importacao: {e}"))?;
    let mut imported = 0;

    for note in notes {
        let created_at = if note.created_at.is_empty() {
            Utc::now().to_rfc3339()
        } else {
            note.created_at
        };
        let updated_at = note.updated_at.unwrap_or_else(|| created_at.clone());
        let pinned_val = if note.pinned { 1 } else { 0 };

        tx.execute(
            "INSERT INTO notes (content, embedding, tags, pinned, reminder_at, created_at, updated_at, source) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![note.content, note.embedding, note.tags, pinned_val, note.reminder_at, created_at, updated_at, if note.source.trim().is_empty() { "manual" } else { &note.source }],
        ).map_err(|error| format!("Nao foi possivel importar nota: {error}"))?;
        let id = tx.last_insert_rowid();
        let url_inputs = note
            .urls
            .iter()
            .map(|item| NoteUrlInput {
                url: item.url.clone(),
                title: item.title.clone(),
                created_at: Some(item.created_at.clone()),
            })
            .collect::<Vec<_>>();
        insert_note_urls(&tx, id, &url_inputs)?;
        imported += 1;
    }
    tx.commit()
        .map_err(|e| format!("Nao foi possivel confirmar importacao: {e}"))?;
    Ok(imported)
}

#[tauri::command]
fn get_cached_embedding(
    state: tauri::State<DbState>,
    hash: String,
) -> Result<Option<String>, String> {
    let conn = state.0.lock().map_err(|e| e.to_string())?;
    let mut statement = conn
        .prepare("SELECT embedding FROM embedding_cache WHERE hash = ?1")
        .map_err(|error| format!("Nao foi possivel preparar cache: {error}"))?;

    let mut rows = statement
        .query(params![hash])
        .map_err(|error| format!("Nao foi possivel consultar cache: {error}"))?;

    match rows
        .next()
        .map_err(|error| format!("Nao foi possivel ler cache: {error}"))?
    {
        Some(row) => row
            .get::<_, String>(0)
            .map(Some)
            .map_err(|error| format!("Cache invalido: {error}")),
        None => Ok(None),
    }
}

#[tauri::command]
fn save_cached_embedding(
    state: tauri::State<DbState>,
    hash: String,
    embedding: String,
    model_name: Option<String>,
    dimensions: Option<i64>,
    normalization: Option<String>,
    version: Option<String>,
) -> Result<(), String> {
    let conn = state.0.lock().map_err(|e| e.to_string())?;
    let created_at = Utc::now().to_rfc3339();

    conn.execute(
        "
        INSERT INTO embedding_cache (
            hash, embedding, model_name, dimensions, normalization, version, created_at
        )
        VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
        ON CONFLICT(hash) DO UPDATE SET
            embedding = excluded.embedding,
            model_name = excluded.model_name,
            dimensions = excluded.dimensions,
            normalization = excluded.normalization,
            version = excluded.version,
            created_at = excluded.created_at
        ",
        params![
            hash,
            embedding,
            model_name.unwrap_or_default(),
            dimensions.unwrap_or_default(),
            normalization.unwrap_or_default(),
            version.unwrap_or_default(),
            created_at
        ],
    )
    .map_err(|error| format!("Nao foi possivel salvar cache: {error}"))?;

    Ok(())
}

// ── Chat History Commands ──

#[tauri::command]
fn get_chat_history(state: tauri::State<DbState>) -> Result<Vec<ChatSession>, String> {
    let conn = state.0.lock().map_err(|e| e.to_string())?;
    let mut stmt = conn
        .prepare("SELECT id, title, messages, created_at, updated_at FROM chat_history ORDER BY updated_at DESC")
        .map_err(|e| e.to_string())?;

    let sessions = stmt
        .query_map([], |row| {
            Ok(ChatSession {
                id: row.get(0)?,
                title: row.get(1)?,
                messages: row.get(2)?,
                created_at: row.get(3)?,
                updated_at: row.get(4)?,
            })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;

    Ok(sessions)
}

#[tauri::command]
fn save_chat_session(
    state: tauri::State<DbState>,
    id: Option<i64>,
    title: String,
    messages: String,
) -> Result<i64, String> {
    let conn = state.0.lock().map_err(|e| e.to_string())?;
    let now = Utc::now().to_rfc3339();

    if let Some(session_id) = id {
        conn.execute(
            "UPDATE chat_history SET title = ?1, messages = ?2, updated_at = ?3 WHERE id = ?4",
            params![title, messages, now, session_id],
        )
        .map_err(|e| e.to_string())?;
        Ok(session_id)
    } else {
        conn.execute(
            "INSERT INTO chat_history (title, messages, created_at, updated_at) VALUES (?1, ?2, ?3, ?4)",
            params![title, messages, now, now],
        )
        .map_err(|e| e.to_string())?;
        Ok(conn.last_insert_rowid())
    }
}

#[tauri::command]
fn delete_chat_session(state: tauri::State<DbState>, id: i64) -> Result<(), String> {
    let conn = state.0.lock().map_err(|e| e.to_string())?;
    conn.execute("DELETE FROM chat_history WHERE id = ?1", params![id])
        .map_err(|e| e.to_string())?;
    Ok(())
}

#[tauri::command]
fn clear_chat_history(state: tauri::State<DbState>) -> Result<(), String> {
    let conn = state.0.lock().map_err(|e| e.to_string())?;
    conn.execute("DELETE FROM chat_history", [])
        .map_err(|e| e.to_string())?;
    Ok(())
}

// ── Servidores locais llama-server ──

/// Processos iniciados pela própria aplicação, por servidor.
///
/// Apenas os processos guardados aqui podem ser encerrados pelo app. Um
/// llama-server que já estava rodando antes é apenas detectado via health check.
#[derive(Default)]
pub struct ServerState(pub Mutex<HashMap<String, std::process::Child>>);

#[cfg(windows)]
const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;

fn normalize_server_kind(kind: &str) -> Result<String, String> {
    match kind {
        "chat" => Ok("chat".to_string()),
        "embedding" => Ok("embedding".to_string()),
        other => Err(format!("Servidor desconhecido: {other}")),
    }
}

/// Divide uma linha de comando Windows em programa + argumentos.
///
/// Segue as regras do CommandLineToArgvW: separadores delimitam argumentos,
/// aspas agrupam valores com espaços e barras invertidas antes de aspas
/// podem escapá-las. Caminhos entre aspas (com espaços) são preservados.
/// Normaliza a sintaxe de shell que aparece ao copiar um comando de terminal.
///
/// Remove o operador de chamada `&` e resolve as continuacoes de linha com
/// crase. O app nao executa por shell: o primeiro token precisa ser o
/// executavel, nao um metacaractere do shell.
fn normalize_shell_syntax(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();

    while let Some(c) = chars.next() {
        if c == '`' {
            // Crase seguida de espaco/quebra = continuacao de linha: vira um espaco.
            while matches!(chars.peek(), Some(next) if next.is_whitespace()) {
                chars.next();
            }
            out.push(' ');
            continue;
        }
        out.push(c);
    }

    // Operador de chamada do PowerShell: `& "programa.exe" args...`
    let trimmed = out.trim_start();
    trimmed.strip_prefix('&').unwrap_or(trimmed).to_string()
}

fn parse_command_line(input: &str) -> Result<Vec<String>, String> {
    let input = &normalize_shell_syntax(input);
    let mut args: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut has_token = false;

    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                in_quotes = !in_quotes;
                has_token = true;
            }
            '\\' => {
                let mut backslashes = 1;
                while let Some('\\') = chars.peek() {
                    backslashes += 1;
                    chars.next();
                }

                if let Some(&'"') = chars.peek() {
                    // Metade das barras escapa a barra, a outra escapa a aspa.
                    for _ in 0..(backslashes / 2) {
                        current.push('\\');
                    }
                    if backslashes % 2 == 0 {
                        in_quotes = !in_quotes;
                    } else {
                        current.push('"');
                    }
                    chars.next();
                } else {
                    for _ in 0..backslashes {
                        current.push('\\');
                    }
                }
                has_token = true;
            }
            c if c.is_whitespace() && !in_quotes => {
                if has_token {
                    args.push(std::mem::take(&mut current));
                    has_token = false;
                }
            }
            c => {
                current.push(c);
                has_token = true;
            }
        }
    }

    if in_quotes {
        return Err("Aspas nao balanceadas no comando configurado.".to_string());
    }

    if has_token {
        args.push(current);
    }

    Ok(args)
}

/// Inicia um llama-server em processo e janela de console próprios.
///
/// O processo e independente do app: continua rodando depois que o comando
/// termina, com stdout/stderr visiveis para diagnostico.
#[tauri::command]
fn start_llama_server(
    state: tauri::State<ServerState>,
    kind: String,
    command: String,
) -> Result<bool, String> {
    let key = normalize_server_kind(&kind)?;

    if command.trim().is_empty() {
        return Err("Nenhum comando configurado para este servidor.".to_string());
    }

    let parts = parse_command_line(&command)?;
    let program = parts
        .first()
        .cloned()
        .ok_or_else(|| "Comando configurado vazio.".to_string())?;

    let mut builder = std::process::Command::new(&program);
    builder
        .args(&parts[1..])
        .stdin(std::process::Stdio::inherit())
        .stdout(std::process::Stdio::inherit())
        .stderr(std::process::Stdio::inherit());

    // Janela de console propria: os logs do llama-server ficam visiveis.
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        builder.creation_flags(CREATE_NEW_CONSOLE);
    }

    let child = builder.spawn().map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            return format!(
                "Executavel nao encontrado: {program}\nConfira o caminho e as aspas do comando configurado."
            );
        }
        format!("Nao foi possivel iniciar '{program}': {error}")
    })?;

    let mut servers = state.0.lock().map_err(|e| e.to_string())?;
    servers.insert(key, child);

    Ok(true)
}

/// Timeouts do ciclo Parar: processo sumir e porta liberar.
const STOP_PROCESS_TIMEOUT_SECS: u64 = 15;
const STOP_PORT_TIMEOUT_SECS: u64 = 10;
const STOP_POLL_MS: u64 = 100;

/// A porta esta livre? Um bind bem-sucedido significa que ninguem escuta nela.
fn port_is_free(port: u16) -> bool {
    TcpListener::bind(("127.0.0.1", port)).is_ok()
}

/// Encerra o processo e so conclui quando o PID desapareceu E a porta liberou.
///
/// `TerminateProcess` e assincrono: um novo start precisa esperar a saida real
/// para nao disputar VRAM com o processo que ainda esta finalizando.
/// Sem `port`, apenas a saida do processo e confirmada.
fn terminate_and_wait(child: &mut std::process::Child, port: Option<u16>) -> Result<(), String> {
    // Processo ja finalizado nao precisa de kill; a espera abaixo confirma a saida.
    if !matches!(child.try_wait(), Ok(Some(_))) {
        child
            .kill()
            .map_err(|error| format!("Nao foi possivel encerrar o processo: {error}"))?;
    }

    let deadline = Instant::now() + Duration::from_secs(STOP_PROCESS_TIMEOUT_SECS);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if Instant::now() >= deadline {
                    return Err(format!(
                        "O processo nao encerrou em {STOP_PROCESS_TIMEOUT_SECS}s. \
                         Feche a janela de console ou encerre o processo manualmente e tente de novo."
                    ));
                }
                thread::sleep(Duration::from_millis(STOP_POLL_MS));
            }
            Err(error) => return Err(format!("Falha ao confirmar a saida do processo: {error}")),
        }
    }

    if let Some(port) = port {
        let deadline = Instant::now() + Duration::from_secs(STOP_PORT_TIMEOUT_SECS);
        while !port_is_free(port) {
            if Instant::now() >= deadline {
                return Err(format!(
                    "O processo encerrou, mas a porta {port} continua em uso por outro processo."
                ));
            }
            thread::sleep(Duration::from_millis(STOP_POLL_MS));
        }
    }

    Ok(())
}

/// Encerra apenas o processo iniciado pela propria aplicacao.
///
/// Retorna false quando o app nao e dono do processo (servidor previamente
/// iniciado pelo usuario) — nesse caso nada e encerrado.
/// O comando so resolve depois da confirmacao de saida (e da porta livre),
/// para que um novo start nunca crie um segundo llama-server por cima do antigo.
#[tauri::command]
fn stop_llama_server(
    state: tauri::State<ServerState>,
    kind: String,
    port: Option<u16>,
) -> Result<bool, String> {
    let key = normalize_server_kind(&kind)?;

    let mut servers = state.0.lock().map_err(|e| e.to_string())?;
    let Some(mut child) = servers.remove(&key) else {
        return Ok(false);
    };
    // Solta o lock durante a espera: outros comandos nao podem ficar bloqueados.
    drop(servers);

    let result = terminate_and_wait(&mut child, port);
    if result.is_err() {
        // Devolve o handle para que o usuario possa tentar parar de novo.
        let mut servers = state.0.lock().map_err(|e| e.to_string())?;
        servers.insert(key, child);
    }
    result?;

    Ok(true)
}

/// Informa se o app iniciou (e portanto pode encerrar) aquele servidor.
#[tauri::command]
fn is_llama_server_owned(state: tauri::State<ServerState>, kind: String) -> Result<bool, String> {
    let key = normalize_server_kind(&kind)?;
    let servers = state.0.lock().map_err(|e| e.to_string())?;
    Ok(servers.contains_key(&key))
}

pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_shell::init())
        .setup(|app| {
            let conn =
                open_and_migrate_database(app.handle()).expect("Falha ao abrir e migrar SQLite");
            let db = Arc::new(Mutex::new(conn));
            app.manage(DbState(db.clone()));
            app.manage(ServerState::default());
            // Servidor de sincronização Android: token gerado na primeira vez
            // (ou o configurado via sync_token) e porta via sync_port.
            let mut config = load_config(app.handle());
            let token = ensure_sync_token(&mut config);
            let browser_token = ensure_browser_capture_token(&mut config);
            let port = sync_port_for(&config);
            if save_config(app.handle(), &config).is_ok() {
                spawn_sync_server(db, port, token, browser_token, app.handle().clone());
            } else {
                eprintln!("[sync] nao foi possivel persistir o token; servidor nao iniciado");
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            save_note,
            list_notes,
            search_notes_text,
            delete_note,
            update_note,
            toggle_pin_note,
            delete_all_notes,
            export_notes_json,
            import_notes_json,
            get_cached_embedding,
            save_cached_embedding,
            sync_embedding_profile,
            get_embedding_profile,
            start_llama_server,
            stop_llama_server,
            is_llama_server_owned,
            get_chat_history,
            save_chat_session,
            delete_chat_session,
            clear_chat_history,
            get_config,
            get_browser_capture_token,
            set_config,
            remove_config,
            ensure_mcp_config
        ])
        .run(tauri::generate_context!())
        .expect("erro ao executar o aplicativo Tauri");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_program_and_arguments() {
        let parts = parse_command_line("llama-server.exe -m model.gguf --port 8080").unwrap();
        assert_eq!(
            parts,
            vec!["llama-server.exe", "-m", "model.gguf", "--port", "8080"]
        );
    }

    #[test]
    fn keeps_quoted_paths_with_spaces_together() {
        let parts = parse_command_line(
            r#""C:\Trabalhos\Modelos\llama bin\llama-server.exe" -m "C:\Modelos\meu modelo.gguf" --port 8081"#,
        )
        .unwrap();

        assert_eq!(parts[0], r"C:\Trabalhos\Modelos\llama bin\llama-server.exe");
        assert_eq!(parts[1], "-m");
        assert_eq!(parts[2], r"C:\Modelos\meu modelo.gguf");
        assert_eq!(parts[3], "--port");
        assert_eq!(parts[4], "8081");
    }

    #[test]
    fn preserves_backslashes_in_unquoted_windows_paths() {
        let parts = parse_command_line(r"C:\bin\llama-server.exe -m C:\m\model.gguf").unwrap();
        assert_eq!(parts[0], r"C:\bin\llama-server.exe");
        assert_eq!(parts[2], r"C:\m\model.gguf");
    }

    #[test]
    fn collapses_extra_whitespace() {
        let parts = parse_command_line("  llama-server.exe   -ngl 99  ").unwrap();
        assert_eq!(parts, vec!["llama-server.exe", "-ngl", "99"]);
    }

    #[test]
    fn port_is_free_detects_listener() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        assert!(!port_is_free(port));
        drop(listener);
        assert!(port_is_free(port));
    }

    #[test]
    fn treats_empty_quoted_value_as_token() {
        let parts = parse_command_line(r#"llama-server.exe -p "" --port 8080"#).unwrap();
        assert_eq!(parts, vec!["llama-server.exe", "-p", "", "--port", "8080"]);
    }

    #[test]
    fn rejects_unbalanced_quotes() {
        assert!(parse_command_line(r#"llama-server.exe -m "model.gguf"#).is_err());
    }

    #[test]
    fn returns_no_parts_for_blank_command() {
        assert!(parse_command_line("   ").unwrap().is_empty());
    }

    #[test]
    fn rejects_unknown_server_kind() {
        assert!(normalize_server_kind("outro").is_err());
        assert!(normalize_server_kind("chat").is_ok());
        assert!(normalize_server_kind("embedding").is_ok());
    }

    #[test]
    fn ignores_powershell_call_operator() {
        let parts = parse_command_line(
            r#"& "C:\Trabalhos\Modelos\llama-server.exe" -m "C:\Modelos\bge-m3.gguf" --port 8081"#,
        )
        .unwrap();

        assert_eq!(parts[0], r"C:\Trabalhos\Modelos\llama-server.exe");
        assert_eq!(parts[1], "-m");
        assert_eq!(parts[2], r"C:\Modelos\bge-m3.gguf");
    }

    #[test]
    fn resolves_powershell_line_continuation() {
        // Mesmo comando colado do terminal, com crases e quebras de linha.
        let parts = parse_command_line(
            "& \"C:\\bin\\llama-server.exe\" `\r\n  -m \"C:\\m\\bge-m3.gguf\" `\r\n  --embedding `\r\n  --port 8081",
        )
        .unwrap();

        assert_eq!(parts[0], r"C:\bin\llama-server.exe");
        assert_eq!(parts[2], r"C:\m\bge-m3.gguf");
        assert!(parts.contains(&"--embedding".to_string()));
        assert!(parts.contains(&"8081".to_string()));
        assert!(!parts.iter().any(|arg| arg.contains('`')));
    }

    #[test]
    fn keeps_arguments_that_merely_start_with_ampersand() {
        // Só o operador de chamada inicial é removido; argumentos são preservados.
        let parts = parse_command_line(r#"llama-server.exe --jinja "&x" "#).unwrap();
        assert_eq!(parts[0], "llama-server.exe");
        assert_eq!(parts[2], "&x");
    }

    // --- Limpeza de cache de embeddings após exclusão de nota ---

    fn cache_test_connection() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "
            PRAGMA foreign_keys = ON;
            CREATE TABLE notes (id INTEGER PRIMARY KEY, content TEXT NOT NULL, embedding TEXT NOT NULL);
            CREATE TABLE embedding_cache (hash TEXT PRIMARY KEY, embedding TEXT NOT NULL);
            ",
        )
        .unwrap();
        conn
    }

    fn cache_row_count(conn: &Connection, hash: &str) -> i64 {
        conn.query_row(
            "SELECT COUNT(*) FROM embedding_cache WHERE hash = ?1",
            params![hash],
            |row| row.get(0),
        )
        .unwrap()
    }

    #[test]
    fn removes_orphan_cache_entry_after_note_deletion() {
        let conn = cache_test_connection();
        conn.execute(
            "INSERT INTO notes (id, content, embedding) VALUES (1, 'conteudo a', '[]')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO embedding_cache (hash, embedding) VALUES ('key-a', '[1,0]')",
            [],
        )
        .unwrap();

        conn.execute("DELETE FROM notes WHERE id = 1", []).unwrap();
        prune_orphan_cache_entry(&conn, Some("key-a".to_string()), "conteudo a").unwrap();

        assert_eq!(cache_row_count(&conn, "key-a"), 0);
    }

    #[test]
    fn preserves_cache_entry_still_used_by_another_note() {
        // Notas com o mesmo conteúdo compartilham a chave de cache.
        let conn = cache_test_connection();
        conn.execute(
            "INSERT INTO notes (id, content, embedding) VALUES (1, 'igual', '[]')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO notes (id, content, embedding) VALUES (2, 'igual', '[]')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO embedding_cache (hash, embedding) VALUES ('key-igual', '[1,0]')",
            [],
        )
        .unwrap();

        conn.execute("DELETE FROM notes WHERE id = 1", []).unwrap();
        prune_orphan_cache_entry(&conn, Some("key-igual".to_string()), "igual").unwrap();

        assert_eq!(cache_row_count(&conn, "key-igual"), 1);
    }

    #[test]
    fn keeps_cache_when_no_key_is_provided() {
        // Sem chave não há como saber o que é órfão: a limpeza é no-op.
        let conn = cache_test_connection();
        conn.execute(
            "INSERT INTO embedding_cache (hash, embedding) VALUES ('key-x', '[1,0]')",
            [],
        )
        .unwrap();

        prune_orphan_cache_entry(&conn, None, "qualquer").unwrap();

        assert_eq!(cache_row_count(&conn, "key-x"), 1);
    }

    // --- Sincronização Android <-> PC ---

    fn sync_test_connection() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "
            CREATE TABLE notes (
                id INTEGER PRIMARY KEY,
                content TEXT NOT NULL,
                embedding TEXT NOT NULL,
                tags TEXT NOT NULL DEFAULT '',
                pinned INTEGER NOT NULL DEFAULT 0,
                reminder_at TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT,
                client_id TEXT,
                source TEXT NOT NULL DEFAULT 'manual'
            );
            CREATE UNIQUE INDEX idx_notes_client_id ON notes(client_id);
            CREATE TABLE note_urls (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                note_id INTEGER NOT NULL,
                url TEXT NOT NULL,
                title TEXT,
                created_at TEXT NOT NULL,
                FOREIGN KEY(note_id) REFERENCES notes(id) ON DELETE CASCADE,
                UNIQUE(note_id, url)
            );
            ",
        )
        .unwrap();
        conn
    }

    fn sync_note_count(conn: &Connection) -> i64 {
        conn.query_row("SELECT COUNT(*) FROM notes", [], |row| row.get(0))
            .unwrap()
    }

    fn sync_item(client_id: &str, content: &str) -> SyncMemoryInput {
        SyncMemoryInput {
            client_id: Some(client_id.to_string()),
            content: Some(content.to_string()),
            tags: Some("celular".to_string()),
            created_at: Some("2026-10-06T12:00:00Z".to_string()),
        }
    }

    #[test]
    fn note_metadata_migration_preserves_legacy_content_and_embeddings() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "PRAGMA foreign_keys = ON;
             CREATE TABLE notes (
                id INTEGER PRIMARY KEY,
                content TEXT NOT NULL,
                embedding TEXT NOT NULL,
                tags TEXT DEFAULT '',
                pinned INTEGER DEFAULT 0,
                reminder_at TEXT,
                created_at TEXT,
                updated_at TEXT
             );
             INSERT INTO notes (id, content, embedding, created_at)
             VALUES (1, 'nota antiga', '[0.1,0.2]', '2026-01-01T00:00:00Z');",
        )
        .unwrap();

        ensure_note_metadata_schema(&conn).unwrap();

        let (source, embedding): (String, String) = conn
            .query_row(
                "SELECT source, embedding FROM notes WHERE id = 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(source, "manual");
        assert_eq!(embedding, "[0.1,0.2]");

        conn.execute(
            "INSERT INTO note_urls (note_id, url, created_at) VALUES (1, 'https://example.com', '2026-01-01T00:00:00Z')",
            [],
        )
        .unwrap();
        conn.execute("DELETE FROM notes WHERE id = 1", []).unwrap();
        let remaining_urls: i64 = conn
            .query_row("SELECT COUNT(*) FROM note_urls", [], |row| row.get(0))
            .unwrap();
        assert_eq!(remaining_urls, 0);
    }

    #[test]
    fn legacy_note_backup_defaults_to_manual_source_and_no_urls() {
        let json = r#"{"id":1,"content":"nota antiga","embedding":"[]","tags":"","pinned":false,"reminder_at":null,"created_at":"2026-01-01T00:00:00Z","updated_at":null}"#;
        let note: Note = serde_json::from_str(json).unwrap();
        assert_eq!(note.source, "manual");
        assert!(note.urls.is_empty());
    }

    #[test]
    fn text_search_matches_url_and_title_and_returns_references() {
        let conn = sync_test_connection();
        conn.execute(
            "INSERT INTO notes (id, content, embedding, tags, created_at, source) VALUES (1, 'Anotação salva', '[]', '', '2026-01-01T00:00:00Z', 'browser')",
            [],
        ).unwrap();
        conn.execute(
            "INSERT INTO note_urls (note_id, url, title, created_at) VALUES (1, 'https://example.com/deep-learning', 'Deep Learning', '2026-01-01T00:00:00Z')",
            [],
        ).unwrap();

        let by_title = search_notes_text_in_db(&conn, "deep learning", 10).unwrap();
        let by_url = search_notes_text_in_db(&conn, "example.com", 10).unwrap();
        assert_eq!(by_title.len(), 1);
        assert_eq!(by_url.len(), 1);
        assert_eq!(by_title[0].source, "browser");
        assert_eq!(by_title[0].urls[0].title.as_deref(), Some("Deep Learning"));
    }

    #[test]
    fn note_backup_roundtrip_keeps_source_and_url_metadata() {
        let note = Note {
            id: 7,
            content: "nota com referência".to_string(),
            embedding: "[0.1,0.2]".to_string(),
            tags: "leitura".to_string(),
            pinned: false,
            reminder_at: None,
            created_at: "2026-01-01T00:00:00Z".to_string(),
            updated_at: None,
            source: "browser".to_string(),
            urls: vec![NoteUrl {
                id: 11,
                url: "https://example.com/artigo".to_string(),
                title: Some("Artigo".to_string()),
                created_at: "2026-01-01T00:00:00Z".to_string(),
            }],
        };
        let json = serde_json::to_string(&note).unwrap();
        let restored: Note = serde_json::from_str(&json).unwrap();
        assert_eq!(restored.source, "browser");
        assert_eq!(restored.urls.len(), 1);
        assert_eq!(restored.urls[0].title.as_deref(), Some("Artigo"));
    }

    #[test]
    fn note_urls_allow_multiple_references_and_deduplicate_per_note() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "PRAGMA foreign_keys = ON;
             CREATE TABLE notes (id INTEGER PRIMARY KEY);
             CREATE TABLE note_urls (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                note_id INTEGER NOT NULL,
                url TEXT NOT NULL,
                title TEXT,
                created_at TEXT NOT NULL,
                FOREIGN KEY(note_id) REFERENCES notes(id) ON DELETE CASCADE,
                UNIQUE(note_id, url)
             );",
        )
        .unwrap();
        conn.execute("INSERT INTO notes (id) VALUES (1)", [])
            .unwrap();
        let urls = vec![
            NoteUrlInput {
                url: "https://example.com/a".into(),
                title: Some("Primeiro título".into()),
                created_at: None,
            },
            NoteUrlInput {
                url: "https://example.com/b".into(),
                title: None,
                created_at: None,
            },
            NoteUrlInput {
                url: "https://example.com/a".into(),
                title: Some("Título atualizado".into()),
                created_at: None,
            },
            NoteUrlInput {
                url: "https://example.com/a".into(),
                title: None,
                created_at: None,
            },
        ];
        let saved = insert_note_urls(&conn, 1, &urls).unwrap();
        assert_eq!(saved.len(), 2);
        assert_eq!(saved[0].title.as_deref(), Some("Título atualizado"));
    }

    #[test]
    fn android_sync_marks_source_without_changing_idempotency() {
        let conn = sync_test_connection();
        let (id, inserted) = insert_synced_note(
            &conn,
            "android-source",
            "texto",
            "celular",
            "2026-01-01T00:00:00Z",
        )
        .unwrap();
        assert!(inserted);
        let source: String = conn
            .query_row(
                "SELECT source FROM notes WHERE id = ?1",
                params![id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(source, "android");
    }

    #[test]
    fn sync_accepts_new_memory_with_cell_capture_timestamp() {
        let conn = sync_test_connection();
        let (accepted, inserted) =
            handle_sync_batch(&conn, vec![sync_item("uuid-1", "comprar pão")]);

        assert_eq!(accepted.len(), 1);
        assert_eq!(inserted, 1);
        assert_eq!(accepted[0].client_id, "uuid-1");
        assert_eq!(sync_note_count(&conn), 1);
        let (created_at, embedding): (String, String) = conn
            .query_row(
                "SELECT created_at, embedding FROM notes WHERE client_id = 'uuid-1'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        // created_at da captura é preservado (não o horário do recebimento);
        // embedding fica vazio para o reindex posterior no PC.
        assert_eq!(created_at, "2026-10-06T12:00:00Z");
        assert_eq!(embedding, "[]");
    }

    #[test]
    fn sync_resend_after_timeout_does_not_duplicate() {
        // Timeout clássico: o PC gravou mas a resposta se perdeu; o Android
        // reenvia o mesmo lote. O reenvio retorna "já existia" como aceito,
        // permitindo ao celular apagar sem duplicar.
        let conn = sync_test_connection();
        let (first, first_inserted) =
            handle_sync_batch(&conn, vec![sync_item("uuid-timeout", "ligar para o banco")]);
        let (second, second_inserted) =
            handle_sync_batch(&conn, vec![sync_item("uuid-timeout", "ligar para o banco")]);

        assert_eq!(first.len(), 1);
        assert_eq!(second.len(), 1);
        assert_eq!(first_inserted, 1);
        // Reenvio idempotente é aceito no ACK mas não conta como inserção nova
        // — é o que evita notificar a interface à toa.
        assert_eq!(second_inserted, 0);
        assert_eq!(first[0].note_id, second[0].note_id);
        assert_eq!(sync_note_count(&conn), 1);
    }

    #[test]
    fn sync_partial_failure_accepts_only_valid_items() {
        // Falha parcial: itens inválidos são ignorados sem abortar o resto;
        // o celular mantém apenas o que não foi aceito.
        let conn = sync_test_connection();
        let (accepted, inserted) = handle_sync_batch(
            &conn,
            vec![
                sync_item("uuid-ok", "memória válida"),
                sync_item("", "sem client_id"),
                SyncMemoryInput {
                    client_id: Some("uuid-vazio".to_string()),
                    content: Some("   ".to_string()),
                    tags: None,
                    created_at: None,
                },
            ],
        );

        assert_eq!(accepted.len(), 1);
        assert_eq!(inserted, 1);
        assert_eq!(accepted[0].client_id, "uuid-ok");
        assert_eq!(sync_note_count(&conn), 1);
    }

    #[test]
    fn sync_same_text_twice_creates_two_notes() {
        // Mesmo texto capturado duas vezes tem UUIDs diferentes: são duas
        // capturas legítimas, não duplicatas (o app já tem fluxo de "quase
        // duplicadas" para o humano decidir).
        let conn = sync_test_connection();
        let (accepted, inserted) = handle_sync_batch(
            &conn,
            vec![
                sync_item("uuid-a", "mesmo texto"),
                sync_item("uuid-b", "mesmo texto"),
            ],
        );

        assert_eq!(accepted.len(), 2);
        assert_eq!(inserted, 2);
        assert_ne!(accepted[0].note_id, accepted[1].note_id);
        assert_eq!(sync_note_count(&conn), 2);
    }

    #[test]
    fn sync_port_defaults_and_token_is_generated_once() {
        let empty: HashMap<String, String> = HashMap::new();
        assert_eq!(sync_port_for(&empty), SYNC_DEFAULT_PORT);

        let mut custom = HashMap::new();
        custom.insert(SYNC_PORT_KEY.to_string(), "not-a-port".to_string());
        assert_eq!(sync_port_for(&custom), SYNC_DEFAULT_PORT);

        let mut config = HashMap::new();
        let first = ensure_sync_token(&mut config);
        assert_eq!(first.len(), 32);
        assert!(first.bytes().all(|byte| byte.is_ascii_hexdigit()));
        let second = ensure_sync_token(&mut config);
        assert_eq!(first, second);
    }

    #[test]
    fn browser_capture_token_is_separate_and_persistent() {
        let mut config = HashMap::new();
        let android = ensure_sync_token(&mut config);
        let browser = ensure_browser_capture_token(&mut config);
        assert_ne!(android, browser);
        assert_eq!(browser.len(), 32);
        assert_eq!(ensure_browser_capture_token(&mut config), browser);
    }

    #[test]
    fn sync_response_has_matching_content_length() {
        let bytes = sync_response("200 OK", r#"{"accepted":[]}"#);
        let text = String::from_utf8(bytes).unwrap();
        let declared: usize = text
            .lines()
            .find(|line| line.to_lowercase().starts_with("content-length:"))
            .and_then(|line| line.split(':').nth(1))
            .and_then(|value| value.trim().parse().ok())
            .unwrap();
        let body = text.split("\r\n\r\n").nth(1).unwrap();
        assert_eq!(declared, body.len());
    }

    // --- HTTP de ponta a ponta (TCP real, porta efêmera) ---

    fn sync_e2e_server() -> (std::net::SocketAddr, Arc<Mutex<Connection>>, String) {
        let notify: SyncNotifier = Arc::new(|_| {});
        sync_e2e_server_with_notify(notify)
    }

    /// Variante com callback de notificação observável: prova que o evento da
    /// interface só dispara quando há inserção real no SQLite.
    fn sync_e2e_server_with_notify(
        notify: SyncNotifier,
    ) -> (std::net::SocketAddr, Arc<Mutex<Connection>>, String) {
        let conn = sync_test_connection();
        let db = Arc::new(Mutex::new(conn));
        let token = "token-teste-e2e".to_string();
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let thread_db = db.clone();
        let thread_token = token.clone();
        let browser_token = "token-browser-teste".to_string();
        thread::spawn(move || {
            serve_sync_connections(listener, &thread_db, &thread_token, &browser_token, &notify)
        });
        (addr, db, token)
    }

    fn sync_e2e_post(addr: &std::net::SocketAddr, token: &str, body: &str) -> String {
        use std::io::{Read, Write};
        let mut stream = std::net::TcpStream::connect(addr).unwrap();
        let request = format!(
            "POST /memories HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(request.as_bytes()).unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).unwrap();
        String::from_utf8(response).unwrap()
    }

    fn browser_e2e_post(addr: &std::net::SocketAddr, token: &str, body: &str) -> String {
        use std::io::{Read, Write};
        let mut stream = std::net::TcpStream::connect(addr).unwrap();
        let request = format!(
            "POST /capture HTTP/1.1\r\nHost: 127.0.0.1\r\nOrigin: chrome-extension://test\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(request.as_bytes()).unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).unwrap();
        String::from_utf8(response).unwrap()
    }

    fn browser_e2e_options(addr: &std::net::SocketAddr) -> String {
        use std::io::{Read, Write};
        let mut stream = std::net::TcpStream::connect(addr).unwrap();
        let request = "OPTIONS /capture HTTP/1.1\r\nHost: 127.0.0.1\r\nOrigin: chrome-extension://test\r\nAccess-Control-Request-Method: POST\r\nAccess-Control-Request-Headers: authorization,content-type\r\nAccess-Control-Request-Private-Network: true\r\nConnection: close\r\n\r\n";
        stream.write_all(request.as_bytes()).unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).unwrap();
        String::from_utf8(response).unwrap()
    }

    fn sync_e2e_get(addr: &std::net::SocketAddr, path: &str, token: Option<&str>) -> String {
        use std::io::{Read, Write};
        let mut stream = std::net::TcpStream::connect(addr).unwrap();
        let auth = token
            .map(|t| format!("Authorization: Bearer {t}\r\n"))
            .unwrap_or_default();
        let request =
            format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth}Connection: close\r\n\r\n");
        stream.write_all(request.as_bytes()).unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).unwrap();
        String::from_utf8(response).unwrap()
    }

    #[test]
    fn browser_capture_accepts_only_loopback_peers() {
        let local = std::net::SocketAddr::from(([127, 0, 0, 1], 32173));
        let lan = std::net::SocketAddr::from(([192, 168, 1, 20], 32173));
        let ipv6_local = std::net::SocketAddr::from(([0, 0, 0, 0, 0, 0, 0, 1], 32173));
        assert!(is_loopback_peer(&local));
        assert!(is_loopback_peer(&ipv6_local));
        assert!(!is_loopback_peer(&lan));
    }

    #[test]
    fn browser_capture_preflight_and_idempotent_post_work_with_separate_token() {
        let (addr, db, android_token) = sync_e2e_server();
        let preflight = browser_e2e_options(&addr);
        assert!(preflight.starts_with("HTTP/1.1 204"));
        assert!(preflight
            .to_ascii_lowercase()
            .contains("access-control-allow-origin: *"));
        assert!(preflight
            .to_ascii_lowercase()
            .contains("access-control-allow-private-network: true"));
        assert!(preflight
            .to_ascii_lowercase()
            .contains("access-control-allow-headers: authorization, content-type"));

        let body = r#"{"client_id":"550e8400-e29b-41d4-a716-446655440000","content":"Resumo da página","source_title":"Artigo de teste","tags":"web, leitura","urls":[{"url":"https://example.com/artigo","title":"Artigo de teste"}]}"#;
        let unauthorized = browser_e2e_post(&addr, &android_token, body);
        assert!(unauthorized.starts_with("HTTP/1.1 401"));

        let browser_token_cannot_sync =
            sync_e2e_post(&addr, "token-browser-teste", r#"{"memories":[]}"#);
        assert!(browser_token_cannot_sync.starts_with("HTTP/1.1 401"));

        let response = browser_e2e_post(&addr, "token-browser-teste", body);
        assert!(response.starts_with("HTTP/1.1 200"));
        assert!(response
            .to_ascii_lowercase()
            .contains("access-control-allow-origin: *"));
        let response_body = response.split("\r\n\r\n").nth(1).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(response_body).unwrap();
        assert_eq!(parsed["accepted"], true);
        assert_eq!(parsed["note_id"], 1);

        {
            let conn = db.lock().unwrap();
            let (content, source): (String, String) = conn
                .query_row(
                    "SELECT content, source FROM notes WHERE id = 1",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .unwrap();
            assert_eq!(content, "Resumo da página");
            assert_eq!(source, "browser");
            let url_count: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM note_urls WHERE note_id = 1",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(url_count, 1);
        }

        let retry = browser_e2e_post(&addr, "token-browser-teste", body);
        assert!(retry.starts_with("HTTP/1.1 200"));
        let retry_body = retry.split("\r\n\r\n").nth(1).unwrap();
        let retry_parsed: serde_json::Value = serde_json::from_str(retry_body).unwrap();
        assert_eq!(retry_parsed["note_id"], 1);
        assert_eq!(sync_note_count(&db.lock().unwrap()), 1);
    }

    #[test]
    fn sync_e2e_rejects_malformed_http_headers() {
        let (addr, _, token) = sync_e2e_server();
        let mut stream = std::net::TcpStream::connect(addr).unwrap();
        let request = format!(
            "POST /memories HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {token}\r\nContent-Length: invalid\r\n\r\n{{}}"
        );
        stream.write_all(request.as_bytes()).unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).unwrap();
        assert!(String::from_utf8(response)
            .unwrap()
            .starts_with("HTTP/1.1 400"));
    }

    #[test]
    fn sync_e2e_rejects_chunked_transfer_encoding() {
        let (addr, _, token) = sync_e2e_server();
        let mut stream = std::net::TcpStream::connect(addr).unwrap();
        let request = format!(
            "POST /memories HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {token}\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n"
        );
        stream.write_all(request.as_bytes()).unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).unwrap();
        assert!(String::from_utf8(response)
            .unwrap()
            .starts_with("HTTP/1.1 400"));
    }

    #[test]
    fn sync_e2e_rejects_missing_token() {
        let (addr, _, _) = sync_e2e_server();
        let response = sync_e2e_post(&addr, "token-errado", r#"{"memories":[]}"#);
        assert!(response.starts_with("HTTP/1.1 401"));
        // Sem token nenhum também é 401.
        let response = sync_e2e_get(&addr, "/health", None);
        assert!(response.starts_with("HTTP/1.1 401"));
    }

    #[test]
    fn sync_e2e_health_accepts_valid_token() {
        let (addr, _, token) = sync_e2e_server();
        let response = sync_e2e_get(&addr, "/health", Some(&token));
        assert!(response.starts_with("HTTP/1.1 200"));
        assert!(response.ends_with(r#"{"ok":true}"#));
    }

    #[test]
    fn sync_e2e_post_persists_and_acks_after_commit() {
        // Prova do contrato ACK: a resposta 200 só sai depois do INSERT, e o
        // corpo lista exatamente o que foi commitado.
        let (addr, db, token) = sync_e2e_server();
        let body = r#"{"memories":[{"client_id":"e2e-1","content":"memória do celular","tags":"compras","created_at":"2026-10-06T12:00:00Z"}]}"#;
        let response = sync_e2e_post(&addr, &token, body);

        assert!(response.starts_with("HTTP/1.1 200"));
        let response_body = response.split("\r\n\r\n").nth(1).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(response_body).unwrap();
        assert_eq!(parsed["accepted"][0]["client_id"], "e2e-1");
        assert_eq!(parsed["accepted"][0]["note_id"], 1);

        // Persistido de verdade: consulta pela conexão compartilhada.
        {
            let conn = db.lock().unwrap();
            let (content, client_id): (String, String) = conn
                .query_row(
                    "SELECT content, client_id FROM notes WHERE id = 1",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .unwrap();
            assert_eq!(content, "memória do celular");
            assert_eq!(client_id, "e2e-1");
        }

        // Reenvio (timeout simulado): não duplica e o ACK repete o mesmo id.
        let retry = sync_e2e_post(&addr, &token, body);
        let retry_body = retry.split("\r\n\r\n").nth(1).unwrap();
        let retry_parsed: serde_json::Value = serde_json::from_str(retry_body).unwrap();
        assert_eq!(retry_parsed["accepted"][0]["note_id"], 1);
        assert_eq!(sync_note_count(&db.lock().unwrap()), 1);
    }

    #[test]
    fn sync_e2e_rejects_invalid_body_without_persisting() {
        let (addr, db, token) = sync_e2e_server();
        let response = sync_e2e_post(&addr, &token, "isto não é json {");
        assert!(response.starts_with("HTTP/1.1 400"));
        let conn = db.lock().unwrap();
        assert_eq!(sync_note_count(&conn), 0);
    }

    #[test]
    fn sync_e2e_notifies_interface_only_on_real_insert() {
        // Prova da integração interface: POST novo notifica com a contagem de
        // inserções; reenvio idempotente responde ACK mas NÃO notifica (a nota
        // já está na lista — recarregar seria trabalho inútil).
        use std::sync::atomic::{AtomicUsize, Ordering};

        static NOTIFY_CALLS: AtomicUsize = AtomicUsize::new(0);
        static NOTIFY_TOTAL: AtomicUsize = AtomicUsize::new(0);
        static NOTIFY: fn(usize) = |inserted| {
            NOTIFY_CALLS.fetch_add(1, Ordering::SeqCst);
            NOTIFY_TOTAL.fetch_add(inserted, Ordering::SeqCst);
        };
        NOTIFY_CALLS.store(0, Ordering::SeqCst);
        NOTIFY_TOTAL.store(0, Ordering::SeqCst);

        let (addr, db, token) = sync_e2e_server_with_notify(Arc::new(NOTIFY));
        let body = r#"{"memories":[{"client_id":"notify-1","content":"nota que avisa a interface","tags":"","created_at":"2026-10-06T12:00:00Z"}]}"#;

        let response = sync_e2e_post(&addr, &token, body);
        assert!(response.starts_with("HTTP/1.1 200"));
        // Dá um respiro para a thread HTTP processar antes de afirmar.
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert_eq!(NOTIFY_CALLS.load(Ordering::SeqCst), 1);
        assert_eq!(NOTIFY_TOTAL.load(Ordering::SeqCst), 1);

        // Reenvio: ACK repete o id, mas nenhuma notificação nova.
        let retry = sync_e2e_post(&addr, &token, body);
        assert!(retry.starts_with("HTTP/1.1 200"));
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert_eq!(NOTIFY_CALLS.load(Ordering::SeqCst), 1);
        assert_eq!(sync_note_count(&db.lock().unwrap()), 1);
    }
}
