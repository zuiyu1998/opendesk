//! 本地持久化：配对令牌、主机身份、客户端指纹（TOFU）与十六进制工具。
//!
//! 默认目录：`%APPDATA%\opendesk`（可用 `OPENDESK_HOME` 覆盖，测试与多实例使用）。
//! 文件均为纯文本，便于排查；不写入日志。

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

/// 数据目录内的文件集合。
pub struct Store {
    dir: PathBuf,
}

impl Store {
    /// 使用默认数据目录（必要时创建）。
    ///
    /// 若默认位置不可写（例如受限的终端/沙箱只允许工作区写入），依次回退到
    /// 程序所在目录下的 `.opendesk`、当前目录下的 `.opendesk`；显式设置
    /// `OPENDESK_HOME` 时不做回退，避免掩盖配置错误。
    pub fn default_store() -> Result<Self> {
        let primary = data_dir();
        if let Err(primary_err) = Self::at(&primary) {
            if std::env::var_os("OPENDESK_HOME").is_some() {
                return Err(primary_err.context("OPENDESK_HOME 指向的目录不可用，请检查路径或权限"));
            }
            let mut last_err = primary_err;
            for candidate in fallback_dirs(&primary) {
                match Self::at(&candidate) {
                    Ok(store) => {
                        eprintln!(
                            "警告: 数据目录 {} 不可写（{last_err:#}），改用 {}；可用 OPENDESK_HOME 覆盖",
                            primary.display(),
                            candidate.display()
                        );
                        return Ok(store);
                    }
                    Err(err) => last_err = err,
                }
            }
            return Err(last_err.context(format!(
                "无法创建任何数据目录（首选 {}）。请设置 OPENDESK_HOME 指向可写目录，\
                 或将程序移到可写路径后运行",
                primary.display()
            )));
        }
        Self::at(&primary)
    }

    /// 指定目录（测试用）。
    pub fn at(dir: impl Into<PathBuf>) -> Result<Self> {
        let dir = dir.into();
        fs::create_dir_all(&dir).with_context(|| format!("无法创建数据目录 {}", dir.display()))?;
        Ok(Self { dir })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// 读取或生成配对令牌（32 字节随机数的十六进制）。
    pub fn token(&self) -> Result<String> {
        let path = self.dir.join("token");
        if let Ok(text) = fs::read_to_string(&path) {
            let token = text.trim().to_string();
            if token.len() == 64 && hex_decode(&token).is_ok() {
                return Ok(token);
            }
        }
        let token = hex_encode(&random_bytes(32));
        write_private(&path, &token)?;
        Ok(token)
    }

    /// 读取或生成 9 位数字连接 ID（`id` 文件）。
    ///
    /// ID 只用于在 ID 服务上定位本机，不承担认证职责；令牌与证书指纹仍然有效。
    pub fn instance_id(&self) -> Result<String> {
        let path = self.dir.join("id");
        if let Ok(text) = fs::read_to_string(&path) {
            let id = text.trim().to_string();
            if valid_instance_id(&id) {
                return Ok(id);
            }
        }
        let id = format_instance_id(&random_bytes(8));
        write_private(&path, &id)?;
        Ok(id)
    }

    /// 读取或生成 ID 注册 secret（`id.secret`）。
    ///
    /// 同一 ID 的 secret 一旦占用，其他人无法用不同 secret 抢注（见 `ids`）。
    pub fn instance_secret(&self) -> Result<String> {
        let path = self.dir.join("id.secret");
        if let Ok(text) = fs::read_to_string(&path) {
            let secret = text.trim().to_string();
            if secret.len() == 64 && hex_decode(&secret).is_ok() {
                return Ok(secret);
            }
        }
        let secret = hex_encode(&random_bytes(32));
        write_private(&path, &secret)?;
        Ok(secret)
    }

    /// 读取或生成中继票据 HMAC secret（`relay.secret`）。
    ///
    /// ID 服务与中继服务必须使用同一个 secret（同一数据目录或手工复制）。
    pub fn relay_secret(&self) -> Result<String> {
        let path = self.dir.join("relay.secret");
        if let Ok(text) = fs::read_to_string(&path) {
            let secret = text.trim().to_string();
            if secret.len() == 64 && hex_decode(&secret).is_ok() {
                return Ok(secret);
            }
        }
        let secret = hex_encode(&random_bytes(32));
        write_private(&path, &secret)?;
        Ok(secret)
    }

    /// 读取客户端为某地址固定下来的主机身份。
    pub fn load_pin(&self, addr: &str) -> Result<Option<[u8; 32]>> {
        let path = self.dir.join("pins");
        let Ok(text) = fs::read_to_string(&path) else {
            return Ok(None);
        };
        for line in text.lines() {
            let Some((stored_addr, id_hex)) = line.split_once(' ') else {
                continue;
            };
            if stored_addr != addr {
                continue;
            }
            let bytes = hex_decode(id_hex.trim()).context("pins 文件中的身份不是合法十六进制")?;
            if bytes.len() != 32 {
                bail!("pins 文件中的身份长度不是 32 字节");
            }
            let mut id = [0u8; 32];
            id.copy_from_slice(&bytes);
            return Ok(Some(id));
        }
        Ok(None)
    }

    /// 写入或更新某地址的主机身份。
    pub fn store_pin(&self, addr: &str, id: [u8; 32]) -> Result<()> {
        let path = self.dir.join("pins");
        let mut lines: Vec<String> = fs::read_to_string(&path)
            .unwrap_or_default()
            .lines()
            .filter(|line| !line.starts_with(&format!("{addr} ")))
            .map(str::to_string)
            .collect();
        lines.push(format!("{addr} {}", hex_encode(&id)));
        let mut text = lines.join("\n");
        text.push('\n');
        write_private(&path, &text)
    }

    /// 清除某地址的固定身份（`--reset-pin`）。
    pub fn clear_pin(&self, addr: &str) -> Result<()> {
        let path = self.dir.join("pins");
        let Ok(text) = fs::read_to_string(&path) else {
            return Ok(());
        };
        let lines: Vec<&str> = text
            .lines()
            .filter(|line| !line.starts_with(&format!("{addr} ")))
            .collect();
        let mut new_text = lines.join("\n");
        if !new_text.is_empty() {
            new_text.push('\n');
        }
        fs::write(&path, new_text).context("写入 pins 文件失败")?;
        Ok(())
    }
}

/// 解析监听地址，兼容 IPv6 字面量（`::`、`2001:db8::1`）与 `host:port`。
pub fn socket_addr(bind: &str, port: u16) -> Result<std::net::SocketAddr> {
    let text = if bind.contains(':') && !bind.starts_with('[') {
        format!("[{bind}]:{port}")
    } else {
        format!("{bind}:{port}")
    };
    text.parse()
        .with_context(|| format!("监听地址 {bind}:{port} 非法"))
}

/// `config.toml` 的完整结构（`serde` 反序列化 + 默认值）。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(default)]
#[derive(Default)]
pub struct Config {
    pub host: HostSection,
    pub client: ClientSection,
    pub log: LogSection,
    pub id: IdSection,
    pub audio: AudioSection,
    pub relay: RelaySection,
    pub connection: ConnectionSection,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct RelaySection {
    /// 是否启用中继（主机反向隧道 + 客户端中继路径）
    pub enabled: bool,
    /// 中继服务地址（QUIC），同时用于 ID 服务下发给客户端
    pub server: String,
    /// `opendesk relay` 监听地址
    pub bind: String,
    /// `opendesk relay` 监听端口
    pub port: u16,
    /// `opendesk relay` 的 TCP/TLS 监听端口（UDP 被封时回退；部署可用 443）
    pub tcp_port: u16,
    /// 每会话带宽上限（Mbps，0 = 不限）
    pub max_bandwidth_mbps: u32,
    /// 最大并发中继会话
    pub max_sessions: u32,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct ConnectionSection {
    /// 优先尝试直连/打洞；失败再走中继
    pub prefer_direct: bool,
    /// 直连/打洞总预算（毫秒）
    pub direct_timeout_ms: u64,
    /// 中继连接预算（毫秒）
    pub relay_timeout_ms: u64,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct IdSection {
    /// ID 服务器地址（QUIC）
    pub server: String,
    /// 主机是否向 ID 服务器注册
    pub enabled: bool,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct AudioSection {
    pub enabled: bool,
    pub bitrate_kbps: u32,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct HostSection {
    pub bind: String,
    pub port: u16,
    pub display: u32,
    pub fps: f32,
    pub max_width: u32,
    pub jpeg_quality: u8,
    pub strips: usize,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(default)]
#[derive(Default)]
pub struct ClientSection {
    /// 未提供位置参数时使用的默认主机地址
    pub last_host: Option<String>,
    /// 可选的默认令牌（也可用 `--token` 覆盖）
    pub token: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct LogSection {
    pub level: String,
    /// 日志目录；为空时使用数据目录下的 `logs`
    pub dir: Option<String>,
}

impl Default for HostSection {
    fn default() -> Self {
        Self {
            bind: "0.0.0.0".into(),
            port: crate::protocol::DEFAULT_PORT,
            display: 0,
            fps: 20.0,
            max_width: 1920,
            jpeg_quality: 70,
            strips: 4,
        }
    }
}

impl Default for LogSection {
    fn default() -> Self {
        Self {
            level: "info".into(),
            dir: None,
        }
    }
}

impl Default for IdSection {
    fn default() -> Self {
        Self {
            server: "127.0.0.1:47821".into(),
            enabled: true,
        }
    }
}

impl Default for AudioSection {
    fn default() -> Self {
        Self {
            enabled: true,
            bitrate_kbps: 48,
        }
    }
}

impl Default for RelaySection {
    fn default() -> Self {
        Self {
            enabled: false,
            server: "127.0.0.1:47822".into(),
            bind: "0.0.0.0".into(),
            port: 47822,
            tcp_port: 47823,
            max_bandwidth_mbps: 0,
            max_sessions: 1024,
        }
    }
}

impl Default for ConnectionSection {
    fn default() -> Self {
        Self {
            prefer_direct: true,
            direct_timeout_ms: 1500,
            relay_timeout_ms: 3000,
        }
    }
}

impl Config {
    /// 读取 `config.toml`；不存在时写入默认文件并返回默认值。
    pub fn load(store: &Store) -> Result<(Self, PathBuf)> {
        let path = store.dir().join("config.toml");
        if !path.exists() {
            let default = Self::default();
            let text = toml::to_string_pretty(&default).context("生成默认配置失败")?;
            std::fs::write(&path, text).with_context(|| format!("写入 {} 失败", path.display()))?;
            return Ok((default, path));
        }
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("读取 {} 失败", path.display()))?;
        let config: Self = toml::from_str(&text)
            .with_context(|| format!("解析 {} 失败（请检查 TOML 语法）", path.display()))?;

        // 兼容 0.0.1 之前生成的配置：文件里没有 [audio]/[id] 段时追加默认段，
        // 让用户能在 config.toml 中直接看到并修改（默认启用）。
        let appended = missing_section_snippets(&text);
        if !appended.is_empty() {
            let mut updated = text;
            if !updated.ends_with('\n') {
                updated.push('\n');
            }
            updated.push_str(&appended);
            std::fs::write(&path, updated)
                .with_context(|| format!("补充 {} 的默认配置段失败", path.display()))?;
            tracing::info!(path = %path.display(), "已为旧配置补充 [audio]/[id] 默认段");
        }
        Ok((config, path))
    }

    /// 日志目录：配置覆盖或数据目录下的 `logs`。
    pub fn log_dir(&self, store: &Store) -> PathBuf {
        self.log
            .dir
            .as_ref()
            .map(PathBuf::from)
            .unwrap_or_else(|| store.dir().join("logs"))
    }
}

/// 给旧 `config.toml` 补齐 0.0.1 新增的 `[audio]` / `[id]` 段（已有则不动）。
fn missing_section_snippets(text: &str) -> String {
    let Ok(value) = toml::from_str::<toml::Table>(text) else {
        return String::new();
    };
    let mut snippets = String::new();
    if !value.contains_key("audio") {
        snippets.push_str(
            "\n# 0.0.1 新增：音频（默认启用；enabled = false 可关闭，bitrate_kbps 16-256）\n\
             [audio]\nenabled = true\nbitrate_kbps = 48\n",
        );
    }
    if !value.contains_key("id") {
        snippets.push_str(
            "\n# 0.0.1 新增：ID 服务（默认启用；enabled = false 后只能按地址连接）\n\
             [id]\nenabled = true\nserver = \"127.0.0.1:47821\"\n",
        );
    }
    if !value.contains_key("relay") {
        snippets.push_str(
            "\n# 0.0.1 新增：中继/隧道（默认关闭；启用后主机反向连中继、客户端可走中继）\n\
             [relay]\nenabled = false\nserver = \"127.0.0.1:47822\"\n\
             bind = \"0.0.0.0\"\nport = 47822\ntcp_port = 47823\nmax_bandwidth_mbps = 0\nmax_sessions = 1024\n",
        );
    }
    if !value.contains_key("connection") {
        snippets.push_str(
            "\n# 0.0.2 新增：连接策略（直连/打洞优先，失败自动走中继）\n\
             [connection]\nprefer_direct = true\ndirect_timeout_ms = 1500\nrelay_timeout_ms = 3000\n",
        );
    }
    snippets
}

/// 默认数据目录。
pub fn data_dir() -> PathBuf {
    if let Ok(home) = std::env::var("OPENDESK_HOME") {
        return PathBuf::from(home);
    }
    #[cfg(windows)]
    if let Ok(appdata) = std::env::var("APPDATA") {
        return PathBuf::from(appdata).join("opendesk");
    }
    PathBuf::from(".opendesk")
}

/// 默认目录不可写时的候选目录（按优先级）。
fn fallback_dirs(primary: &Path) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe()
        && let Some(parent) = exe.parent()
    {
        let dir = parent.join(".opendesk");
        if dir != primary {
            candidates.push(dir);
        }
    }
    let cwd_dir = PathBuf::from(".opendesk");
    if cwd_dir != primary {
        candidates.push(cwd_dir);
    }
    candidates
}

/// 校验 ID 是否是 6–12 位数字。
pub fn valid_instance_id(id: &str) -> bool {
    (6..=12).contains(&id.len()) && id.bytes().all(|byte| byte.is_ascii_digit())
}

/// 由随机字节生成 9 位数字 ID（避免以 0 开头，便于口头/输入）。
fn format_instance_id(bytes: &[u8]) -> String {
    let mut value = 0u64;
    for (i, byte) in bytes.iter().take(8).enumerate() {
        value |= (*byte as u64) << (8 * i);
    }
    format!("{}", value % 900_000_000 + 100_000_000)
}

fn write_private(path: &Path, content: &str) -> Result<()> {
    fs::write(path, content).with_context(|| format!("写入 {} 失败", path.display()))
}

/// 生成密码学安全随机数。
pub fn random_bytes(len: usize) -> Vec<u8> {
    let mut buf = vec![0u8; len];
    #[cfg(windows)]
    {
        use windows_sys::Win32::Security::Cryptography::{
            BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom,
        };
        // SAFETY: 传入本进程拥有的缓冲区，长度与缓冲区一致；使用系统首选 RNG。
        let status = unsafe {
            BCryptGenRandom(
                std::ptr::null_mut(),
                buf.as_mut_ptr(),
                buf.len() as u32,
                BCRYPT_USE_SYSTEM_PREFERRED_RNG,
            )
        };
        if status == 0 {
            return buf;
        }
        eprintln!("BCryptGenRandom 失败（0x{status:08x}），回退到时间熵");
    }
    fallback_random(&mut buf);
    buf
}

/// 非 Windows 或系统 RNG 不可用时的弱回退：时间 + 进程号 + 计数器。
fn fallback_random(buf: &mut [u8]) {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let mut seed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0x9E37_79B9_7F4A_7C15);
    seed ^= std::process::id() as u64;
    seed ^= COUNTER.fetch_add(1, Ordering::Relaxed);
    for (i, byte) in buf.iter_mut().enumerate() {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        *byte = ((seed >> (8 * (i % 8))) & 0xFF) as u8;
    }
}

pub fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0F) as usize] as char);
    }
    out
}

pub fn hex_decode(text: &str) -> Result<Vec<u8>> {
    let text = text.trim();
    if !text.len().is_multiple_of(2) {
        bail!("十六进制字符串长度必须为偶数");
    }
    let mut out = Vec::with_capacity(text.len() / 2);
    for pair in text.as_bytes().chunks_exact(2) {
        let hi = hex_value(pair[0])?;
        let lo = hex_value(pair[1])?;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

fn hex_value(byte: u8) -> Result<u8> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        b'A'..=b'F' => Ok(byte - b'A' + 10),
        _ => bail!("非法十六进制字符 {}", byte as char),
    }
}

/// 常量时间比较，用于令牌校验。
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b) {
        diff |= x ^ y;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::path::PathBuf::from("target/test-tmp").join(format!(
            "opendesk-test-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn hex_roundtrip() {
        let bytes = [0u8, 1, 15, 16, 255];
        let encoded = hex_encode(&bytes);
        assert_eq!(encoded, "00010f10ff");
        assert_eq!(hex_decode(&encoded).unwrap(), bytes);
        assert!(hex_decode("abc").is_err());
        assert!(hex_decode("zz").is_err());
    }

    #[test]
    fn token_and_identity_are_persisted() {
        let dir = temp_dir("store");
        let store = Store::at(&dir).unwrap();
        let token = store.token().unwrap();
        assert_eq!(token.len(), 64);
        assert_eq!(store.token().unwrap(), token);
    }

    #[test]
    fn pins_roundtrip_and_clear() {
        let dir = temp_dir("pins");
        let store = Store::at(&dir).unwrap();
        let addr = "127.0.0.1:47820";
        assert!(store.load_pin(addr).unwrap().is_none());

        let id = [9u8; 32];
        store.store_pin(addr, id).unwrap();
        assert_eq!(store.load_pin(addr).unwrap(), Some(id));

        let other = "10.0.0.2:47820";
        store.store_pin(other, [1u8; 32]).unwrap();
        assert_eq!(store.load_pin(addr).unwrap(), Some(id));

        store.clear_pin(addr).unwrap();
        assert!(store.load_pin(addr).unwrap().is_none());
        assert_eq!(store.load_pin(other).unwrap(), Some([1u8; 32]));
    }

    #[test]
    fn config_load_creates_and_roundtrips() {
        let dir = std::path::PathBuf::from("target/test-tmp").join(format!(
            "config-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let store = Store::at(&dir).unwrap();
        let (config, path) = Config::load(&store).unwrap();
        assert!(path.exists(), "首次加载应生成 config.toml");
        assert_eq!(config.host.port, 47820);
        assert_eq!(config.host.fps, 20.0);
        assert!(config.audio.enabled, "音频默认启用");
        assert_eq!(config.audio.bitrate_kbps, 48);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("[audio]"), "默认配置应包含 [audio] 段");
        assert!(text.contains("[id]"), "默认配置应包含 [id] 段");

        let mut edited = config.clone();
        edited.host.fps = 15.0;
        edited.host.max_width = 1280;
        edited.log.level = "debug".to_string();
        std::fs::write(&path, toml::to_string_pretty(&edited).unwrap()).unwrap();

        let (reloaded, _) = Config::load(&store).unwrap();
        assert_eq!(reloaded.host.fps, 15.0);
        assert_eq!(reloaded.host.max_width, 1280);
        assert_eq!(reloaded.log.level, "debug");
    }

    #[test]
    fn old_config_gets_audio_and_id_sections() {
        let dir = temp_dir("config-migrate");
        let store = Store::at(&dir).unwrap();
        let path = dir.join("config.toml");
        fs::write(&path, "[host]\nport = 47820\n").unwrap();

        let (config, _) = Config::load(&store).unwrap();
        assert!(config.audio.enabled, "旧配置应默认启用音频");
        assert_eq!(config.audio.bitrate_kbps, 48);
        assert!(config.id.enabled, "旧配置应默认启用 ID 服务");

        let text = fs::read_to_string(&path).unwrap();
        assert_eq!(
            text.matches("[audio]").count(),
            1,
            "应追加且只追加一次 [audio]"
        );
        assert_eq!(text.matches("[id]").count(), 1, "应追加且只追加一次 [id]");
        assert!(text.contains("enabled = true"));

        // 再次加载不应重复追加
        let (again, _) = Config::load(&store).unwrap();
        assert!(again.audio.enabled);
        let text_again = fs::read_to_string(&path).unwrap();
        assert_eq!(text_again.matches("[audio]").count(), 1);
    }

    #[test]
    fn audio_section_can_be_disabled_from_config() {
        let dir = temp_dir("config-audio-off");
        let store = Store::at(&dir).unwrap();
        let path = dir.join("config.toml");
        fs::write(
            &path,
            "[host]\nport = 47820\n\n[audio]\nenabled = false\nbitrate_kbps = 24\n",
        )
        .unwrap();

        let (config, _) = Config::load(&store).unwrap();
        assert!(!config.audio.enabled, "配置应能关闭音频");
        assert_eq!(config.audio.bitrate_kbps, 24);
        let text = fs::read_to_string(&path).unwrap();
        assert_eq!(
            text.matches("[audio]").count(),
            1,
            "已有 [audio] 不应重复追加"
        );
    }

    #[test]
    fn constant_time_eq_works() {
        assert!(constant_time_eq(b"abcd", b"abcd"));
        assert!(!constant_time_eq(b"abcd", b"abce"));
        assert!(!constant_time_eq(b"abcd", b"abc"));
    }
}
