use anyhow::{anyhow, Context, Result};
use clap::Parser;
use crossterm::{event::{self, Event, KeyCode, KeyEventKind, MouseButton, MouseEvent, MouseEventKind, EnableMouseCapture, DisableMouseCapture}, execute, terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen}};
use ratatui::{backend::CrosstermBackend, layout::{Constraint, Direction, Layout, Rect}, style::{Color, Modifier, Style}, text::{Line, Span}, widgets::{Block, BorderType, Borders, Cell, Clear, Paragraph, Row, Table, Tabs, Wrap}, Frame, Terminal};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{collections::BTreeSet, fs, io, path::PathBuf, process::Stdio, time::{Duration, Instant}};
use tokio::process::Command;
use uuid::Uuid;

#[derive(Parser)]
#[command(name="seekertui", version, about="A social-free Soulseek file sharing TUI")]
struct Args {
    /// slskd base URL (for example http://127.0.0.1:5030)
    #[arg(long, env="SLSKD_URL")]
    url: Option<String>,
    /// slskd API key
    #[arg(long, env="SLSKD_API_KEY")]
    api_key: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
struct Config {
    url: String,
    api_key: String,
    soulseek_username: String,
    soulseek_password: String,
    share_directory: String,
    download_directory: String,
    ignored_users: Vec<String>,
}
impl Default for Config {
    fn default() -> Self { Self { url:"http://127.0.0.1:5030".into(), api_key:String::new(), soulseek_username:String::new(), soulseek_password:String::new(), share_directory:String::new(), download_directory:String::new(), ignored_users:Vec::new() } }
}

#[derive(Clone)]
struct SearchHit { user: String, path: String, size: u64, upload_speed: u64, bitrate: String, length: String }
#[derive(Clone)]
struct Transfer { id: String, user: String, path: String, size: u64, speed: u64, state: String, percent: String }
#[derive(Clone)]
enum TransferDisplayRow { Folder { key:String, user:String, folder:String, files:Vec<usize> }, File(usize) }

#[derive(PartialEq, Clone, Copy)]
enum Tab { Setup, Search, Downloads, Uploads, Shares, Ignore }
struct App {
    tab: Tab, input: String, hits: Vec<SearchHit>, downloads: Vec<Transfer>, uploads: Vec<Transfer>, selected: usize,
    status: String, busy: bool, help: bool, connected: bool, config: Config, client: reqwest::Client,
    setup_mode: u8, setup_field: usize, setup_task: Option<tokio::task::JoinHandle<Result<String>>>,
    search_task: Option<tokio::task::JoinHandle<Result<(String, Vec<SearchHit>)>>>,
    selected_results: BTreeSet<usize>,
    transfer_selected: usize,
    ignore_selected: usize,
    expanded_transfer_folders: BTreeSet<String>,
    last_mouse_click: Option<(Instant, u16, u16)>,
    confirm_clear: bool,
    last_transfer_refresh: Instant,
}

const BG: Color = Color::Rgb(13, 18, 27);
const PANEL: Color = Color::Rgb(21, 29, 41);
const PANEL_ALT: Color = Color::Rgb(27, 37, 51);
const BORDER: Color = Color::Rgb(57, 76, 96);
const TEXT: Color = Color::Rgb(218, 229, 239);
const MUTED: Color = Color::Rgb(132, 153, 173);
const ACCENT: Color = Color::Rgb(74, 220, 199);
const ACCENT_ALT: Color = Color::Rgb(121, 181, 255);
const SELECTED_BG: Color = Color::Rgb(41, 65, 78);

fn panel<'a>(title: &'a str) -> Block<'a> {
    Block::default().borders(Borders::ALL).border_type(BorderType::Rounded)
        .border_style(Style::default().fg(BORDER)).style(Style::default().bg(PANEL).fg(TEXT))
        .title(Span::styled(title, Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)))
}

fn config_path() -> Result<PathBuf> {
    let dirs = directories::ProjectDirs::from("org", "seekertui", "seekertui").context("cannot locate config directory")?;
    fs::create_dir_all(dirs.config_dir())?;
    Ok(dirs.config_dir().join("config.json"))
}
fn read_config() -> Result<Config> {
    let path = config_path()?;
    if path.exists() { return Ok(serde_json::from_slice(&fs::read(path)?)?); }
    Ok(Config::default())
}
fn save_config(c: &Config) -> Result<()> {
    let path = config_path()?;
    fs::write(&path, serde_json::to_vec_pretty(c)?)?;
    #[cfg(unix)] {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

impl App {
    fn api(&self, path: &str) -> reqwest::RequestBuilder {
        self.client.get(format!("{}/api/v0{}", self.config.url.trim_end_matches('/'), path))
            .header("X-API-Key", &self.config.api_key)
    }
    async fn request(&self, method: reqwest::Method, path: &str, body: Option<Value>) -> Result<Value> {
        api_request(&self.client,&self.config.url,&self.config.api_key,method,path,body).await
    }
    fn begin_search(&mut self) {
        let query=self.input.trim().to_owned();
        if query.is_empty() || self.busy { return; }
        self.hits.clear();self.selected=0;self.busy=true;self.status=format!("Searching for {query}…");
        let client=self.client.clone();let url=self.config.url.clone();let key=self.config.api_key.clone();
        self.search_task=Some(tokio::spawn(async move { perform_search(client,url,key,query).await }));
    }
    async fn poll_search(&mut self) {
        if !self.search_task.as_ref().is_some_and(|task|task.is_finished()) { return; }
        let task=self.search_task.take().unwrap();
        match task.await.unwrap_or_else(|e|Err(anyhow!("Search task failed: {e}"))) {
            Ok((query,mut hits))=>{hits.retain(|h|!self.config.ignored_users.iter().any(|u|u.eq_ignore_ascii_case(&h.user)));self.hits=hits;self.selected=0;self.status=format!("{} result(s) for {query} after ignore filter",self.hits.len());}
            Err(e)=>self.status=format!("Search failed: {e}"),
        }
        self.busy=false;
    }
    async fn refresh(&mut self) {
        self.busy = true;
        let connected = self.api("/application").send().await.map(|r| r.status().is_success()).unwrap_or(false);
        self.connected = connected;
        if connected {
            if self.tab == Tab::Setup { self.tab=Tab::Search; }
            let transfers_ok=if self.tab == Tab::Downloads {self.load_transfers(false).await} else if self.tab == Tab::Uploads {self.load_transfers(true).await} else {true};
            if transfers_ok {self.status = "Connected to slskd".into();}
        } else { self.status = "Can't reach slskd. Check connection settings and API key.".into(); }
        self.busy = false;
    }
    async fn download_selected(&mut self) {
        let indexes:Vec<usize>=if self.selected_results.is_empty(){vec![self.selected]}else{self.selected_results.iter().copied().collect()};
        let hits:Vec<SearchHit>=indexes.into_iter().filter_map(|i|self.hits.get(i).cloned()).collect();
        if hits.is_empty(){return;}
        let mut groups:std::collections::BTreeMap<String,Vec<Value>>=std::collections::BTreeMap::new();
        for hit in &hits {groups.entry(hit.user.clone()).or_default().push(json!({"filename":hit.path,"size":hit.size}));}
        let total=hits.len();let expected:Vec<(String,String)>=hits.iter().map(|h|(h.user.clone(),h.path.clone())).collect();let mut queued=0usize;let mut errors=Vec::new();
        for (user,files) in groups {
            match self.request(reqwest::Method::POST,&format!("/transfers/downloads/{}",url_encode(&user)),Some(json!(files))).await {
                Ok(_)=>queued+=files.len(),Err(e)=>errors.push(format!("{user}: {e}")),
            }
        }
        self.selected_results.clear();
        if queued>0 {
            let mut visible=0usize;let mut list_ok=false;
            for attempt in 0..4 {
                list_ok=self.load_transfers(false).await;
                if !list_ok {break;}
                visible=expected.iter().filter(|(user,path)|self.downloads.iter().any(|t|&t.user==user&&&t.path==path)).count();
                if visible>=queued {break;}
                if attempt<3 {tokio::time::sleep(Duration::from_millis(350)).await;}
            }
            if list_ok && visible>=queued {self.status=if errors.is_empty(){format!("slskd lists {visible}/{total} queued files")}else{format!("slskd lists {visible}/{total}; some requests failed: {}",errors.join("; "))};}
            else if list_ok {self.status=format!("slskd accepted {queued}/{total}, but its Downloads list only shows {visible}; check slskd's transfer/server status");}
            else {self.status=format!("slskd accepted {queued}/{total}, but the Downloads list could not be verified: {}",self.status);}
            self.last_transfer_refresh=Instant::now();self.transfer_selected=0;self.tab=Tab::Downloads;
        } else {self.status=if errors.is_empty(){"No files were queued".into()}else{format!("Queued 0/{total}; {}",errors.join("; "))};}
    }
    async fn download_folder(&mut self) {
        let Some(hit)=self.hits.get(self.selected) else{return};
        let user=hit.user.clone();let folder=remote_parent(&hit.path).to_owned();
        let indexes:Vec<usize>=self.hits.iter().enumerate().filter_map(|(i,h)|(h.user==user&&remote_parent(&h.path)==folder).then_some(i)).collect();
        if indexes.is_empty(){return;}
        self.selected_results=indexes.into_iter().collect();
        self.download_selected().await;
    }
    async fn load_transfers(&mut self, upload: bool) -> bool {
        let path = if upload { "/transfers/uploads" } else { "/transfers/downloads" };
        let ok=match self.request(reqwest::Method::GET, path, None).await {
            Ok(v) => { let rows = parse_transfers(&v); if upload {self.uploads=rows;let visible=transfer_display_rows(&self.uploads,&self.expanded_transfer_folders).len();self.transfer_selected=self.transfer_selected.min(visible.saturating_sub(1));} else {self.downloads=rows;let visible=transfer_display_rows(&self.downloads,&self.expanded_transfer_folders).len();self.transfer_selected=self.transfer_selected.min(visible.saturating_sub(1));} true }
            Err(e) => {self.status = format!("Transfer list unavailable: {e}");false}
        };
        self.last_transfer_refresh=Instant::now();
        ok
    }
    async fn remove_selected_transfer(&mut self) {
        let upload=self.tab==Tab::Uploads;
        let rows=if upload{&self.uploads}else{&self.downloads};
        let display=transfer_display_rows(rows,&self.expanded_transfer_folders);
        let Some(row)=display.get(self.transfer_selected).cloned() else {self.status="No transfer selected".into();return};
        let indices=match row {TransferDisplayRow::Folder{files,..}=>files,TransferDisplayRow::File(i)=>vec![i]};
        let direction=if upload{"uploads"}else{"downloads"};
        let mut removed=0usize;let mut errors=Vec::new();
        for index in indices {
            let Some(transfer)=rows.get(index) else{continue};
            if transfer.id.is_empty(){errors.push(format!("{} has no transfer ID",transfer.path));continue;}
            let path=format!("/transfers/{direction}/{}/{}?remove=true",url_encode(&transfer.user),url_encode(&transfer.id));
            match self.request(reqwest::Method::DELETE,&path,None).await {Ok(_)=>removed+=1,Err(e)=>errors.push(e.to_string())}
        }
        if removed>0{self.load_transfers(upload).await;}
        self.status=if errors.is_empty(){format!("Removed {removed} transfer(s)")}else{format!("Removed {removed}; {} failed: {}",errors.len(),errors.into_iter().take(2).collect::<Vec<_>>().join("; "))};
    }
    fn toggle_transfer_folder(&mut self) {
        let rows=if self.tab==Tab::Uploads{&self.uploads}else{&self.downloads};
        let display=transfer_display_rows(rows,&self.expanded_transfer_folders);
        let Some(row)=display.get(self.transfer_selected) else{return};
        let key=match row {TransferDisplayRow::Folder{key,..}=>key.clone(),TransferDisplayRow::File(i)=>transfer_folder_key(&rows[*i].user,remote_parent(&rows[*i].path))};
        if self.expanded_transfer_folders.remove(&key){self.status="Folder collapsed".into();}else{self.expanded_transfer_folders.insert(key);self.status="Folder expanded".into();}
        let rows=if self.tab==Tab::Uploads{&self.uploads}else{&self.downloads};
        self.transfer_selected=self.transfer_selected.min(transfer_display_rows(rows,&self.expanded_transfer_folders).len().saturating_sub(1));
    }
    fn ignore_user(&mut self,username:&str){
        let username=username.trim();if username.is_empty()||username=="?"{self.status="Cannot ignore an unknown username".into();return;}
        if self.config.ignored_users.iter().any(|u|u.eq_ignore_ascii_case(username)){self.status=format!("{username} is already ignored");return;}
        self.config.ignored_users.push(username.to_owned());self.config.ignored_users.sort_by_key(|u|u.to_ascii_lowercase());
        self.hits.retain(|h|!h.user.eq_ignore_ascii_case(username));self.selected=self.selected.min(self.hits.len().saturating_sub(1));self.selected_results.clear();
        self.ignore_selected=self.config.ignored_users.iter().position(|u|u.eq_ignore_ascii_case(username)).unwrap_or(0);
        self.status=match save_config(&self.config){Ok(())=>format!("Added {username} to the ignore list"),Err(e)=>format!("Added {username} for this session, but could not save config: {e}")};
    }
    fn ignore_selected_transfer(&mut self){
        let rows=if self.tab==Tab::Uploads{&self.uploads}else{&self.downloads};let display=transfer_display_rows(rows,&self.expanded_transfer_folders);
        let Some(row)=display.get(self.transfer_selected) else{self.status="No peer selected".into();return};
        let username=match row{TransferDisplayRow::Folder{user,..}=>user.clone(),TransferDisplayRow::File(i)=>rows[*i].user.clone()};self.ignore_user(&username);
    }
    fn unignore_selected(&mut self){
        if self.ignore_selected>=self.config.ignored_users.len(){self.status="Ignore list is empty".into();return;}
        let username=self.config.ignored_users.remove(self.ignore_selected);self.ignore_selected=self.ignore_selected.min(self.config.ignored_users.len().saturating_sub(1));
        self.status=match save_config(&self.config){Ok(())=>format!("Removed {username} from the ignore list"),Err(e)=>format!("Removed {username} for this session, but could not save config: {e}")};
    }
    async fn retry_selected_download(&mut self){
        let display=transfer_display_rows(&self.downloads,&self.expanded_transfer_folders);
        let Some(row)=display.get(self.transfer_selected).cloned() else{self.status="No download selected".into();return};
        let indices=match row{TransferDisplayRow::Folder{files,..}=>files,TransferDisplayRow::File(i)=>vec![i]};
        let candidates:Vec<Transfer>=indices.into_iter().filter_map(|i|self.downloads.get(i).cloned()).filter(|t|!transfer_succeeded(&t.state)).collect();
        if candidates.is_empty(){self.status="Nothing to retry in this selection".into();return;}
        let mut retry=std::collections::BTreeMap::<String,Vec<Value>>::new();let mut errors=Vec::new();
        for transfer in &candidates {
            if transfer.id.is_empty(){errors.push(format!("{} has no transfer ID",transfer.path));continue;}
            let path=format!("/transfers/downloads/{}/{}?remove=true",url_encode(&transfer.user),url_encode(&transfer.id));
            match self.request(reqwest::Method::DELETE,&path,None).await {
                Ok(_)=>retry.entry(transfer.user.clone()).or_default().push(json!({"filename":transfer.path,"size":transfer.size})),
                Err(e)=>errors.push(format!("{}: {e}",transfer.path)),
            }
        }
        let mut queued=0usize;
        for (user,files) in retry {
            let count=files.len();
            match self.request(reqwest::Method::POST,&format!("/transfers/downloads/{}",url_encode(&user)),Some(json!(files))).await {
                Ok(_)=>queued+=count,Err(e)=>errors.push(format!("{user}: {e}")),
            }
        }
        if queued>0{self.load_transfers(false).await;self.last_transfer_refresh=Instant::now();}
        self.status=if errors.is_empty(){format!("Re-queued {queued} download(s)")}else{format!("Re-queued {queued}/{}; {} issue(s): {}",candidates.len(),errors.len(),errors.into_iter().take(2).collect::<Vec<_>>().join("; "))};
    }
    async fn clear_download_queue(&mut self) {
        let transfers=self.downloads.clone();
        if transfers.is_empty(){self.confirm_clear=false;self.status="Download queue is already empty".into();return;}
        let mut removed=0usize;let mut errors=Vec::new();
        if let Err(e)=self.request(reqwest::Method::DELETE,"/transfers/downloads/all/completed",None).await{errors.push(format!("could not clear completed entries: {e}"));}
        for transfer in transfers {
            let state=transfer.state.to_ascii_lowercase();
            if state.contains("complete")||state.contains("succeed")||state.contains("fail")||state.contains("error")||state.contains("cancel")||state.contains("abort"){continue;}
            if transfer.id.is_empty(){errors.push(format!("{} has no transfer ID",transfer.path));continue;}
            let path=format!("/transfers/downloads/{}/{}?remove=true",url_encode(&transfer.user),url_encode(&transfer.id));
            match self.request(reqwest::Method::DELETE,&path,None).await {Ok(_)=>removed+=1,Err(e)=>errors.push(format!("{}: {e}",transfer.path))}
        }
        self.confirm_clear=false;
        self.load_transfers(false).await;
        self.status=if errors.is_empty(){format!("Cleared completed entries and cancelled {removed} active download(s)")}else{format!("Cancelled {removed}; {} failure(s): {}",errors.len(),errors.into_iter().take(2).collect::<Vec<_>>().join("; "))};
    }
}
async fn api_request(client:&reqwest::Client,base:&str,key:&str,method:reqwest::Method,path:&str,body:Option<Value>)->Result<Value>{
        let url = format!("{}/api/v0{}", base.trim_end_matches('/'), path);
        let mut req = client.request(method, url).header("X-API-Key", key);
        if let Some(v) = body { req = req.json(&v); }
        let resp = req.send().await.context("Could not reach slskd")?;
        let status = resp.status();
        let bytes = resp.bytes().await?;
        if !status.is_success() { return Err(anyhow!("slskd returned {status}: {}", String::from_utf8_lossy(&bytes))); }
        if bytes.is_empty() { return Ok(Value::Null); }
        Ok(serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}
async fn perform_search(client:reqwest::Client,url:String,key:String,query:String)->Result<(String,Vec<SearchHit>)>{
    let id=Uuid::new_v4().to_string();
    api_request(&client,&url,&key,reqwest::Method::POST,"/searches",Some(json!({"id":id,"searchText":query,"fileLimit":1000,"responseLimit":100,"filterResponses":true,"searchTimeout":15000}))).await?;
    let mut hits=Vec::new();
    for _ in 0..16 {
        tokio::time::sleep(Duration::from_millis(1000)).await;
        let responses=api_request(&client,&url,&key,reqwest::Method::GET,&format!("/searches/{id}/responses"),None).await?;
        hits=parse_hits(&responses);
        let state=api_request(&client,&url,&key,reqwest::Method::GET,&format!("/searches/{id}"),None).await.unwrap_or(Value::Null);
        let state=state.get("state").and_then(Value::as_str).unwrap_or("").to_ascii_lowercase();
        if state.contains("complete") || state.contains("timedout") || state.contains("failed") { break; }
    }
    Ok((query,hits))
}
impl App {
    fn setup_value_mut(&mut self) -> &mut String {
        match (self.setup_mode, self.setup_field) {
            (1, 0) => &mut self.config.url,
            (1, _) => &mut self.config.api_key,
            (2, 0) => &mut self.config.soulseek_username,
            (2, 1) => &mut self.config.soulseek_password,
            (2, 2) => &mut self.config.share_directory,
            (2, _) => &mut self.config.download_directory,
            _ => &mut self.config.url,
        }
    }
    fn start_local_slskd(&mut self) {
        if self.busy { return; }
        self.busy = true;
        self.status = "Starting slskd; first setup may download its container…".into();
        if let Err(e)=save_config(&self.config) { self.busy=false;self.status=format!("Could not save config.json: {e}");return; }
        let user=self.config.soulseek_username.clone();
        let password=self.config.soulseek_password.clone();
        let share_dir=self.config.share_directory.clone();
        let download_dir=self.config.download_directory.clone();
        self.setup_task=Some(tokio::spawn(async move { prepare_local_slskd(&user,&password,&share_dir,&download_dir).await }));
    }
    async fn poll_local_setup(&mut self) {
        if !self.setup_task.as_ref().is_some_and(|task|task.is_finished()) { return; }
        let task=self.setup_task.take().unwrap();
        let result=task.await.unwrap_or_else(|e|Err(anyhow!("Local setup task failed: {e}")));
        match result {
            Ok(key) => {
                self.config.url = "http://127.0.0.1:5030".into();
                self.config.api_key = key;
                if let Err(e) = save_config(&self.config) {
                    self.status = format!("slskd started, but seekertui could not save its key: {e}");
                } else {
                    self.status = "slskd started; checking connection…".into();
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    self.refresh().await;
                }
            }
            Err(e) => self.status = e.to_string(),
        }
        self.busy = false;
    }
}
async fn prepare_local_slskd(user:&str,password:&str,share_dir:&str,download_dir:&str) -> Result<String> {
        let data = directories::ProjectDirs::from("org", "seekertui", "seekertui")
            .context("cannot locate data directory")?.data_dir().join("slskd");
        fs::create_dir_all(&data)?;
        let key_file=data.join("seekertui-api-key");
        let existing_key=fs::read_to_string(&key_file).ok().map(|s|s.trim().to_owned()).filter(|s|!s.is_empty())
            .or_else(||read_generated_key(&data.join("slskd.yml")));
        let inspect=Command::new("docker").args(["inspect","--format","{{.State.Running}}","seekertui-slskd"]).output().await
            .context("Docker was not found. Install and start Docker Desktop or Docker Engine, then retry.")?;
        if inspect.status.success() {
            let key=existing_key.ok_or_else(||anyhow!("Found the existing slskd container but could not recover its API key from config. See {}",data.join("slskd.yml").display()))?;
            let running=String::from_utf8_lossy(&inspect.stdout).trim()=="true";
            if !running {
                let output=Command::new("docker").args(["start","seekertui-slskd"]).output().await?;
                if !output.status.success(){return Err(anyhow!("Could not start the existing slskd container: {}",String::from_utf8_lossy(&output.stderr).trim()));}
            }
            if !key_file.exists(){fs::write(&key_file,&key)?;}
            #[cfg(unix)] {use std::os::unix::fs::PermissionsExt;fs::set_permissions(&key_file,fs::Permissions::from_mode(0o600))?;}
            return Ok(key);
        }
        if user.trim().is_empty() || password.is_empty() { return Err(anyhow!("Enter your Soulseek username and password first.")); }
        let share = std::fs::canonicalize(share_dir.trim()).with_context(|| format!("Shared folder does not exist: {}", share_dir))?;
        if !share.is_dir() { return Err(anyhow!("The shared path must be a folder.")); }
        let downloads = if download_dir.trim().is_empty() { data.join("downloads") } else { PathBuf::from(download_dir.trim()) };
        fs::create_dir_all(&downloads)?;
        let downloads = fs::canonicalize(downloads)?;
        let key=if let Some(key)=existing_key {key} else {
            let mut random = [0u8; 32];
            getrandom::getrandom(&mut random).map_err(|e| anyhow!("could not generate a random API key: {e}"))?;
            random.iter().map(|b| format!("{b:02x}")).collect::<String>()
        };
        fs::write(&key_file,&key)?;
        #[cfg(unix)] {use std::os::unix::fs::PermissionsExt;fs::set_permissions(&key_file,fs::Permissions::from_mode(0o600))?;}
        let config = format!(
            "soulseek:\n  username: \"{}\"\n  password: \"{}\"\ndirectories:\n  incomplete: /app/incomplete\n  downloads: /downloads\nshares:\n  directories:\n    - /shares\nweb:\n  authentication:\n    api_keys:\n      seekertui:\n        key: \"{}\"\n        role: Administrator\n",
            yaml_quote(user), yaml_quote(password), key
        );
        fs::write(data.join("slskd.yml"), config)?;
        #[cfg(unix)] {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(data.join("slskd.yml"), fs::Permissions::from_mode(0o600))?;
        }
        let data = fs::canonicalize(data)?;
        let share_mount = format!("type=bind,source={},target=/shares,readonly", share.display());
        let download_mount = format!("type=bind,source={},target=/downloads", downloads.display());
        let data_mount = format!("type=bind,source={},target=/app", data.display());
        let output = Command::new("docker")
            .args(["run", "-d", "--name", "seekertui-slskd", "--restart", "unless-stopped",
                "-p", "5030:5030", "-p", "50300:50300", "--mount", &data_mount,
                "--mount", &download_mount, "--mount", &share_mount, "slskd/slskd:latest"])
            .stdin(Stdio::null()).output().await
            .context("Docker was not found. Install and start Docker Desktop or Docker Engine, then retry.")?;
        if !output.status.success() {
            let err = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            if err.contains("already in use") || err.contains("already exists") {
                let start=Command::new("docker").args(["start","seekertui-slskd"]).output().await?;
                if start.status.success(){return Ok(key);}
                return Err(anyhow!("The existing slskd container could not start: {}",String::from_utf8_lossy(&start.stderr).trim()));
            }
            return Err(anyhow!("Could not start slskd in Docker: {err}"));
        }
        Ok(key)
}
fn read_generated_key(path:&std::path::Path)->Option<String>{
    let text=fs::read_to_string(path).ok()?;
    let mut in_api_keys=false;
    for line in text.lines(){
        if line.trim()=="api_keys:" {in_api_keys=true;continue;}
        if in_api_keys && line.starts_with("        key:") {return Some(line.trim().trim_start_matches("key:").trim().trim_matches('"').to_owned());}
    }
    None
}
fn yaml_quote(s: &str) -> String { s.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n").replace('\r', "\\r") }
fn url_encode(s: &str) -> String { s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect() }
fn remote_parent(path:&str)->&str { path.rfind(['/', '\\']).map(|i|&path[..i]).unwrap_or("") }
fn parse_hits(v: &Value) -> Vec<SearchHit> {
    let mut out=Vec::new();
    let groups:Vec<&Value>=if let Some(a)=v.as_array(){a.iter().collect()}else{v.get("responses").and_then(Value::as_array).map(|a|a.iter().collect()).unwrap_or_default()};
    for group in groups {
        let user=group.get("username").or_else(||group.get("user")).and_then(Value::as_str).unwrap_or("?").to_owned();
        let upload_speed=group.get("uploadSpeed").or_else(||group.get("upload_speed")).and_then(Value::as_u64).unwrap_or(0);
        if let Some(files)=group.get("files").and_then(Value::as_array) {
            for file in files {
                let path=file.get("filename").or_else(||file.get("path")).and_then(Value::as_str).unwrap_or("").to_owned();
                if path.is_empty(){continue;}
                out.push(SearchHit{user:user.clone(),path,size:file.get("size").and_then(Value::as_u64).unwrap_or(0),upload_speed,bitrate:file.get("bitRate").or_else(||file.get("bitrate")).map(display_value).unwrap_or_default(),length:file.get("length").map(display_value).unwrap_or_default()});
            }
        } else if let Some(path)=group.get("filename").or_else(||group.get("path")).and_then(Value::as_str) {
            out.push(SearchHit{user,path:path.into(),size:group.get("size").and_then(Value::as_u64).unwrap_or(0),upload_speed,bitrate:String::new(),length:String::new()});
        }
    }
    out.sort_by(|a,b|b.upload_speed.cmp(&a.upload_speed).then_with(||a.user.cmp(&b.user)).then_with(||a.path.cmp(&b.path)));
    out
}
fn parse_transfers(v:&Value)->Vec<Transfer>{
    fn visit(v:&Value,inherited_user:&str,out:&mut Vec<Transfer>){
        let user=v.get("username").or_else(||v.get("user")).and_then(Value::as_str).unwrap_or(inherited_user);
        if let Some(path)=v.get("filename").or_else(||v.get("path")).and_then(Value::as_str){
            out.push(Transfer{id:v.get("id").and_then(Value::as_str).unwrap_or_default().into(),user:user.into(),path:path.into(),size:v.get("size").and_then(Value::as_u64).unwrap_or(0),speed:v.get("averageSpeed").and_then(Value::as_f64).unwrap_or(0.0).max(0.0) as u64,state:v.get("state").or_else(||v.get("status")).map(display_value).unwrap_or_else(||"Queued".into()),percent:v.get("percentComplete").or_else(||v.get("percent")).map(display_value).unwrap_or_default()});
            return;
        }
        for key in ["files","directories","transfers","downloads","uploads","items"] {if let Some(children)=v.get(key).and_then(Value::as_array){for child in children{visit(child,user,out);}}}
    }
    let mut out=Vec::new();if let Some(items)=v.as_array(){for item in items{visit(item,"?",&mut out)}}else{visit(v,"?",&mut out)}out
}
fn display_value(v:&Value)->String { v.as_str().map(str::to_owned).unwrap_or_else(||v.to_string()) }
fn transfer_succeeded(state:&str)->bool{let s=state.to_ascii_lowercase();s.contains("complete")&&s.contains("succeed")}
fn human_size(n:u64)->String { if n==0{return "—".into()} let units=["B","KiB","MiB","GiB","TiB"]; let mut x=n as f64; let mut i=0; while x>=1024. && i<units.len()-1 {x/=1024.;i+=1} format!("{x:.1} {}",units[i]) }
fn human_speed(n:u64)->String { if n==0{return "—".into()} let units=["B/s","KiB/s","MiB/s","GiB/s"]; let mut x=n as f64; let mut i=0; while x>=1024. && i<units.len()-1{x/=1024.;i+=1} format!("{x:.1} {}",units[i]) }
fn transfer_folder_key(user:&str,folder:&str)->String{format!("{user}\u{1f}{folder}")}
fn transfer_display_rows(rows:&[Transfer],expanded:&BTreeSet<String>)->Vec<TransferDisplayRow>{
    let mut groups:std::collections::BTreeMap<(String,String),Vec<usize>>=std::collections::BTreeMap::new();
    for (i,t) in rows.iter().enumerate(){groups.entry((t.user.clone(),remote_parent(&t.path).to_owned())).or_default().push(i);}
    let mut out=Vec::new();
    for ((user,folder),mut files) in groups {files.sort_by(|a,b|rows[*a].path.cmp(&rows[*b].path));let key=transfer_folder_key(&user,&folder);out.push(TransferDisplayRow::Folder{key:key.clone(),user,folder,files:files.clone()});if expanded.contains(&key){out.extend(files.into_iter().map(TransferDisplayRow::File));}}
    out
}
fn percent_value(s:&str)->f64{s.trim().trim_end_matches('%').parse::<f64>().unwrap_or(0.0).clamp(0.0,100.0)}
fn progress_text(percent:f64,width:usize)->String{let filled=((percent/100.0)*width as f64).round() as usize;format!("{}{} {:>3.0}%","█".repeat(filled.min(width)),"░".repeat(width.saturating_sub(filled)),percent)}
fn file_leaf(path:&str)->&str{path.rsplit(['/','\\']).next().unwrap_or(path)}
fn centered(area:Rect,w:u16,h:u16)->Rect { Rect{x:area.x.saturating_add(area.width.saturating_sub(w)/2),y:area.y.saturating_add(area.height.saturating_sub(h)/2),width:w.min(area.width),height:h.min(area.height)} }
fn draw(f:&mut Frame,app:&App) {
    f.render_widget(Block::default().style(Style::default().bg(BG).fg(TEXT)),f.area());
    let chunks=Layout::default().direction(Direction::Vertical).constraints([Constraint::Length(3),Constraint::Min(5),Constraint::Length(2)]).split(f.area());
    let names:Vec<&str>=if app.connected{vec!["Search","Downloads","Uploads","Shares","Ignore"]}else{vec!["Setup","Search","Downloads","Uploads","Shares","Ignore"]};
    let selected=match (app.connected,app.tab) {(false,Tab::Setup)=>0,(false,Tab::Search)=>1,(false,Tab::Downloads)=>2,(false,Tab::Uploads)=>3,(false,Tab::Shares)=>4,(false,Tab::Ignore)=>5,(true,Tab::Search)=>0,(true,Tab::Downloads)=>1,(true,Tab::Uploads)=>2,(true,Tab::Shares)=>3,(true,Tab::Ignore)=>4,(true,Tab::Setup)=>0};
    let tabs=Tabs::new(names.iter().map(|x|Line::from(*x))).select(selected).divider(Span::styled("  •  ",Style::default().fg(BORDER))).block(panel(" SEEKERTUI  ·  SOULSEEK FILE DESK ")).style(Style::default().fg(MUTED).bg(PANEL)).highlight_style(Style::default().fg(ACCENT).bg(PANEL_ALT).add_modifier(Modifier::BOLD)); f.render_widget(tabs,chunks[0]);
    match app.tab {
        Tab::Setup=>draw_setup(f,app,chunks[1]),
        Tab::Search=>draw_search(f,app,chunks[1]),
        Tab::Downloads=>draw_transfers(f,app,false,"Downloads",chunks[1]),
        Tab::Uploads=>draw_transfers(f,app,true,"Uploads",chunks[1]),
        Tab::Shares=>{let text=vec![Line::from(Span::styled("Your shared folders",Style::default().fg(ACCENT).add_modifier(Modifier::BOLD))),Line::from("Configured and served by slskd."),Line::from("Choose shared roots in the Setup flow or slskd configuration."),Line::from("No chat, rooms, messages, or user browsing.")]; f.render_widget(Paragraph::new(text).style(Style::default().fg(TEXT).bg(PANEL)).block(panel(" SHARES ")).wrap(Wrap{trim:true}),chunks[1]);}
        Tab::Ignore=>draw_ignore(f,app,chunks[1]),
    }
    let state=if app.busy{"working"}else if app.connected{"online"}else{"offline"};
    let action=if app.tab==Tab::Search{"[Enter] search / queue  [I] ignore peer  [Space] mark  [a] all  [f] queue folder"}else if app.tab==Tab::Downloads{"[Enter] expand/collapse  [r] retry  [i] ignore  [x] remove  [C] clear"}else if app.tab==Tab::Uploads{"[Enter] expand/collapse  [i] ignore peer  [x] cancel"}else if app.tab==Tab::Ignore{"[x] unignore selected"}else{"[Enter] select"};
    let sections=if app.connected{"[1-5] sections"}else{"[1-6] sections"};
    let refresh_key=if app.tab==Tab::Search{"[r] text"}else if app.tab==Tab::Downloads{"[R] refresh"}else{"[r] refresh"};
    let quit_hint=if app.tab==Tab::Search{"[Ctrl+C] quit"}else{"[q] quit"};
    let footer=Line::from(vec![Span::styled(format!(" ● {state} "),Style::default().fg(if app.connected{ACCENT}else{Color::Rgb(245,120,120)}).add_modifier(Modifier::BOLD)),Span::styled(format!("{}   {sections}  [/] search  {action}  {refresh_key}  [mouse] click / wheel  [?] help  {quit_hint}",app.status),Style::default().fg(MUTED))]); f.render_widget(Paragraph::new(footer).style(Style::default().bg(BG)),chunks[2]);
    if app.help {let area=centered(f.area(),78,24); f.render_widget(Clear,area); f.render_widget(Paragraph::new("Keyboard and mouse\n\nTab or click the top bar   Switch section\n/ or click search field     Edit search\nEnter                       Search / queue checked results\nSpace                       Check or uncheck selected result\na                           Check all results\nf                           Queue visible matches in folder\nr                           Retry selected download / folder\nI / i                       Ignore selected search peer / transfer peer\n↑ / ↓ or wheel              Move through rows\nClick a folder              Expand or collapse it\nDouble-click a result       Queue it\nRight-click a transfer      Cancel and remove it\nx / Delete                  Remove transfer / unignore user\nC                           Clear download queue (confirm with y)\nEsc                         Clear input / dismiss dialog\n?                           Toggle help\nCtrl+C                      Quit\n\nIgnored users are stored locally and filtered from search results.").style(Style::default().bg(PANEL).fg(TEXT)).block(panel(" HELP ")).wrap(Wrap{trim:false}),area);}
    if app.confirm_clear {let area=centered(f.area(),58,7);f.render_widget(Clear,area);f.render_widget(Paragraph::new("Cancel and remove every tracked download?\n\n[y] confirm     [n] / [Esc] keep queue").style(Style::default().bg(PANEL).fg(TEXT)).block(panel(" CLEAR DOWNLOAD QUEUE ")).alignment(ratatui::layout::Alignment::Center),area);}
}
fn draw_setup(f:&mut Frame,app:&App,area:Rect) {
    let mut lines=vec![Line::from(Span::styled("Get connected",Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD))),Line::from("")];
    match app.setup_mode {
        0=>lines.extend([
            Line::from("[d] Set up slskd on this PC (Docker; creates an API key for you)"),
            Line::from("[e] Connect to slskd already running"),
            Line::from("Choose one. No chat or social features are included."),
        ]),
        1=>{
            lines.push(Line::from("Connect to slskd"));
            lines.push(Line::from(format!("{} URL:     {}",if app.setup_field==0{">"}else{" "},app.config.url)));
            let key=if app.config.api_key.is_empty(){"(paste API key)".to_owned()}else{"•".repeat(app.config.api_key.len().min(36))};
            lines.push(Line::from(format!("{} API key: {key}",if app.setup_field==1{">"}else{" "})));
            lines.push(Line::from("Find the key in slskd → Settings → General → API Keys."));
            lines.push(Line::from("Tab or ↑↓ changes field · Enter saves and connects · Esc back"));
        },
        _=>{
            lines.push(Line::from("Set up a local slskd container"));
            lines.push(Line::from(format!("{} Soulseek username: {}",if app.setup_field==0{">"}else{" "},app.config.soulseek_username)));
            lines.push(Line::from(format!("{} Soulseek password: {}",if app.setup_field==1{">"}else{" "},"•".repeat(app.config.soulseek_password.chars().count().min(36)))));
            lines.push(Line::from(format!("{} Folder to share:    {}",if app.setup_field==2{">"}else{" "},app.config.share_directory)));
            lines.push(Line::from(format!("{} Download folder:    {}",if app.setup_field==3{">"}else{" "},app.config.download_directory)));
            lines.push(Line::from("Tab or ↑↓ changes field · Enter advances / starts setup · Esc back"));
            lines.push(Line::from("Docker must be installed and running. Your shared folder is read-only."));
        }
    }
    f.render_widget(Paragraph::new(lines).style(Style::default().fg(TEXT).bg(PANEL)).block(panel(" SETUP ")).wrap(Wrap{trim:false}),area);
}
fn draw_search(f:&mut Frame,app:&App,area:Rect) {
    let rows=Layout::default().direction(Direction::Vertical).constraints([Constraint::Length(3),Constraint::Min(3)]).split(area);
    f.render_widget(Paragraph::new(format!("  {}",app.input)).style(Style::default().fg(TEXT).bg(PANEL_ALT)).block(panel(" SEARCH SOULSEEK  ·  TYPE AND PRESS ENTER ")),rows[0]);
    let header=Row::new(["Sel","User","File","Size","Peer speed","Bitrate","Length"]).style(Style::default().fg(ACCENT).bg(PANEL_ALT).add_modifier(Modifier::BOLD));
    let data=app.hits.iter().enumerate().map(|(i,h)|Row::new(vec![Cell::from(Span::styled(if app.selected_results.contains(&i){"●"}else{"○"},Style::default().fg(if app.selected_results.contains(&i){ACCENT}else{MUTED}))),Cell::from(h.user.clone()),Cell::from(h.path.clone()),Cell::from(human_size(h.size)),Cell::from(Span::styled(human_speed(h.upload_speed),Style::default().fg(ACCENT_ALT))),Cell::from(h.bitrate.clone()),Cell::from(h.length.clone())]).style(Style::default().fg(TEXT).bg(PANEL)));
    let widths=[Constraint::Length(4),Constraint::Length(18),Constraint::Min(24),Constraint::Length(10),Constraint::Length(12),Constraint::Length(10),Constraint::Length(8)];
    let title=format!(" RESULTS  ·  {} ",app.hits.len());
    let t=Table::new(data,widths).header(header).style(Style::default().bg(PANEL).fg(TEXT)).row_highlight_style(Style::default().bg(SELECTED_BG).fg(Color::White).add_modifier(Modifier::BOLD)).block(panel(&title));
    let mut state=ratatui::widgets::TableState::default(); if !app.hits.is_empty(){state.select(Some(app.selected.min(app.hits.len()-1)));} f.render_stateful_widget(t,rows[1],&mut state);
}
fn draw_ignore(f:&mut Frame,app:&App,area:Rect){
    let data=app.config.ignored_users.iter().map(|u|Row::new(vec![Cell::from(Span::styled("×",Style::default().fg(Color::Rgb(245,120,120)).add_modifier(Modifier::BOLD))),Cell::from(u.clone()),Cell::from("Hidden from search results")]).style(Style::default().fg(TEXT).bg(PANEL)));
    let title=format!(" UNRELIABLE USERS  ·  {} ",app.config.ignored_users.len());
    let table=Table::new(data,[Constraint::Length(4),Constraint::Length(24),Constraint::Min(30)]).header(Row::new(["","Username","Effect"]).style(Style::default().fg(ACCENT).bg(PANEL_ALT).add_modifier(Modifier::BOLD))).style(Style::default().fg(TEXT).bg(PANEL)).row_highlight_style(Style::default().bg(SELECTED_BG).fg(Color::White)).block(panel(&title));
    let mut state=ratatui::widgets::TableState::default();if !app.config.ignored_users.is_empty(){state.select(Some(app.ignore_selected.min(app.config.ignored_users.len()-1)));}f.render_stateful_widget(table,area,&mut state);
}
fn draw_transfers(f:&mut Frame,app:&App,upload:bool,title:&str,area:Rect) {
    let rows=if upload{&app.uploads}else{&app.downloads};
    let display=transfer_display_rows(rows,&app.expanded_transfer_folders);
    let header=Row::new(["Peer","Folder / file","Size","Speed","State","Progress"]).style(Style::default().fg(ACCENT).bg(PANEL_ALT).add_modifier(Modifier::BOLD));
    let data=display.iter().map(|row|match row{
        TransferDisplayRow::Folder{key,user,folder,files}=>{
            let expanded=app.expanded_transfer_folders.contains(key);let total=files.iter().map(|i|rows[*i].size).sum::<u64>();let speed=files.iter().map(|i|rows[*i].speed).sum::<u64>();
            let pct=if files.is_empty(){0.0}else{files.iter().map(|i|percent_value(&rows[*i].percent)).sum::<f64>()/files.len() as f64};
            let mut active=0usize;let mut queued=0usize;let mut failed=0usize;let mut complete=0usize;
            for i in files{let s=rows[*i].state.to_ascii_lowercase();if s.contains("abort")||s.contains("fail")||s.contains("error"){failed+=1;}else if s.contains("complete")||s.contains("succeed"){complete+=1;}else if s.contains("progress")||s.contains("transferring")||s.contains("initializing"){active+=1;}else if s.contains("queued"){queued+=1;}}
            let mut states=Vec::new();if active>0{states.push(format!("{active} active"));}if queued>0{states.push(format!("{queued} queued"));}if failed>0{states.push(format!("{failed} failed"));}if complete>0{states.push(format!("{complete} done"));}let state=if states.is_empty(){format!("{} file(s)",files.len())}else{states.join(" · ")};
            let icon=if expanded{"▾"}else{"▸"};let label=if folder.is_empty(){"(root files)".to_owned()}else{folder.clone()};
            Row::new(vec![Cell::from(Span::styled(user.clone(),Style::default().fg(ACCENT).add_modifier(Modifier::BOLD))),Cell::from(format!("{icon} {label}")),Cell::from(format!("{} · {} files",human_size(total),files.len())),Cell::from(Span::styled(human_speed(speed),Style::default().fg(ACCENT_ALT))),Cell::from(Span::styled(state,Style::default().fg(MUTED))),Cell::from(Span::styled(progress_text(pct,8),Style::default().fg(ACCENT)))]).style(Style::default().bg(PANEL_ALT).fg(TEXT).add_modifier(Modifier::BOLD))
        }
        TransferDisplayRow::File(i)=>{let t=&rows[*i];let pct=percent_value(&t.percent);let state_style=if t.state.to_ascii_lowercase().contains("abort")||t.state.to_ascii_lowercase().contains("fail"){Style::default().fg(Color::Rgb(245,120,120))}else if pct>=100.0{Style::default().fg(ACCENT)}else{Style::default().fg(TEXT)};
            Row::new(vec![Cell::from("  ↳"),Cell::from(format!("  {}",file_leaf(&t.path))),Cell::from(human_size(t.size)),Cell::from(Span::styled(human_speed(t.speed),Style::default().fg(ACCENT_ALT))),Cell::from(Span::styled(t.state.clone(),state_style)),Cell::from(Span::styled(progress_text(pct,8),state_style))]).style(Style::default().fg(TEXT).bg(PANEL))
        }
    });
    let panel_title=format!(" {}  ·  {} files  ·  {} folders ",title.to_uppercase(),rows.len(),display.iter().filter(|r|matches!(r,TransferDisplayRow::Folder{..})).count());
    let table=Table::new(data,[Constraint::Length(18),Constraint::Min(24),Constraint::Length(21),Constraint::Length(12),Constraint::Length(20),Constraint::Length(15)]).header(header).style(Style::default().bg(PANEL).fg(TEXT)).row_highlight_style(Style::default().bg(SELECTED_BG).fg(Color::White)).block(panel(&panel_title));
    let mut state=ratatui::widgets::TableState::default();if !display.is_empty(){state.select(Some(app.transfer_selected.min(display.len()-1)));}f.render_stateful_widget(table,area,&mut state);
}

#[tokio::main]
async fn main()->Result<()> {
    let args=Args::parse(); let mut config=read_config()?;
    if config.api_key.is_empty() {
        if let Some(data)=directories::ProjectDirs::from("org","seekertui","seekertui") {
            if let Some(key)=read_generated_key(&data.data_dir().join("slskd").join("slskd.yml")) {config.api_key=key;}
        }
    }
    if let Some(u)=args.url {config.url=u} if let Some(k)=args.api_key {config.api_key=k} save_config(&config)?;
    let client=reqwest::Client::builder().timeout(Duration::from_secs(12)).build()?;
    let first=if config.api_key.is_empty(){Tab::Setup}else{Tab::Search};
    let user_dirs=directories::UserDirs::new();
    if config.share_directory.is_empty(){config.share_directory=user_dirs.as_ref().and_then(|u|{let p=u.home_dir().join("Music");p.is_dir().then(||p.to_string_lossy().into_owned())}).unwrap_or_default();}
    if config.download_directory.is_empty(){config.download_directory=user_dirs.as_ref().and_then(|u|u.download_dir().map(|p|p.to_string_lossy().into_owned())).unwrap_or_default();}
    save_config(&config)?;
    let mut app=App{tab:first,input:String::new(),hits:vec![],downloads:vec![],uploads:vec![],selected:0,selected_results:BTreeSet::new(),transfer_selected:0,ignore_selected:0,expanded_transfer_folders:BTreeSet::new(),last_mouse_click:None,confirm_clear:false,last_transfer_refresh:Instant::now(),status:"Choose local setup or connect to slskd".into(),busy:false,help:false,connected:false,config,client,setup_mode:0,setup_field:0,setup_task:None,search_task:None};
    if !app.config.api_key.is_empty() { app.refresh().await; }
    enable_raw_mode()?; let mut stdout=io::stdout(); execute!(stdout,EnterAlternateScreen,EnableMouseCapture)?; let backend=CrosstermBackend::new(stdout); let mut terminal=Terminal::new(backend)?;
    let result=run(&mut terminal,&mut app).await;
    disable_raw_mode()?; execute!(terminal.backend_mut(),DisableMouseCapture,LeaveAlternateScreen)?; terminal.show_cursor()?; result
}
async fn run(t:&mut Terminal<CrosstermBackend<io::Stdout>>,app:&mut App)->Result<()> {
    loop {
        app.poll_local_setup().await;
        app.poll_search().await;
        if app.connected && matches!(app.tab,Tab::Downloads|Tab::Uploads) && app.last_transfer_refresh.elapsed()>=Duration::from_secs(2){app.load_transfers(app.tab==Tab::Uploads).await;}
        t.draw(|f|draw(f,app))?;
        if event::poll(Duration::from_millis(150))? { match event::read()? {
        Event::Mouse(m)=>handle_mouse(t,app,m).await,
        Event::Key(k)=>{if k.kind!=KeyEventKind::Press{continue}
            match k.code {
                KeyCode::Char('c') if k.modifiers.contains(crossterm::event::KeyModifiers::CONTROL)=>return Ok(()),
                KeyCode::Char('q') if app.tab!=Tab::Setup && app.tab!=Tab::Search=>return Ok(()),
                KeyCode::Char('x')|KeyCode::Delete if matches!(app.tab,Tab::Downloads|Tab::Uploads)=>app.remove_selected_transfer().await,
                KeyCode::Char('x')|KeyCode::Delete if app.tab==Tab::Ignore=>app.unignore_selected(),
                KeyCode::Char('i') if matches!(app.tab,Tab::Downloads|Tab::Uploads)=>app.ignore_selected_transfer(),
                KeyCode::Char('I') if app.tab==Tab::Search=>{if let Some(hit)=app.hits.get(app.selected){let username=hit.user.clone();app.ignore_user(&username);}},
                KeyCode::Char('C') if app.tab==Tab::Downloads && !app.confirm_clear=>app.confirm_clear=true,
                KeyCode::Char('y') if app.confirm_clear=>app.clear_download_queue().await,
                KeyCode::Char('n') if app.confirm_clear=>app.confirm_clear=false,
                KeyCode::Esc if app.confirm_clear=>app.confirm_clear=false,
                KeyCode::Char('?') if app.tab!=Tab::Setup=>app.help=!app.help,
                KeyCode::Esc if app.tab==Tab::Setup && app.setup_mode!=0=>{app.setup_mode=0;app.setup_field=0;app.status="Choose local setup or connect to slskd".into();},
                KeyCode::Esc=>{app.help=false;app.input.clear();},
                KeyCode::Tab=>{if app.tab==Tab::Setup && !app.connected {if app.setup_mode!=0 {let count=if app.setup_mode==1{2}else{4};app.setup_field=(app.setup_field+1)%count;}} else {app.tab=match (app.connected,app.tab){(true,Tab::Search)=>Tab::Downloads,(true,Tab::Downloads)=>Tab::Uploads,(true,Tab::Uploads)=>Tab::Shares,(true,Tab::Shares)=>Tab::Ignore,(true,_)=>Tab::Search,(false,Tab::Setup)=>Tab::Search,(false,Tab::Search)=>Tab::Downloads,(false,Tab::Downloads)=>Tab::Uploads,(false,Tab::Uploads)=>Tab::Shares,(false,Tab::Shares)=>Tab::Ignore,(false,_)=>Tab::Setup};app.selected=0;app.refresh().await;}},
                KeyCode::Char('d') if app.tab==Tab::Setup && app.setup_mode==0=>{app.setup_mode=2;app.setup_field=0;app.status="Enter Soulseek credentials and folders".into();},
                KeyCode::Char('e') if app.tab==Tab::Setup && app.setup_mode==0=>{app.setup_mode=1;app.setup_field=0;app.status="Connect an existing slskd service".into();},
                KeyCode::Char(c) if app.tab==Tab::Setup && app.setup_mode!=0=>app.setup_value_mut().push(c),
                KeyCode::Char('/') if app.tab!=Tab::Setup=>{app.tab=Tab::Search;},
                KeyCode::Char('1') if app.connected=>app.tab=Tab::Search,KeyCode::Char('2') if app.connected=>app.tab=Tab::Downloads,KeyCode::Char('3') if app.connected=>app.tab=Tab::Uploads,KeyCode::Char('4') if app.connected=>app.tab=Tab::Shares,KeyCode::Char('5') if app.connected=>app.tab=Tab::Ignore,
                KeyCode::Char('1') if app.tab!=Tab::Setup && !app.connected=>app.tab=Tab::Setup,KeyCode::Char('2') if app.tab!=Tab::Setup=>app.tab=Tab::Search,KeyCode::Char('3') if app.tab!=Tab::Setup=>app.tab=Tab::Downloads,KeyCode::Char('4') if app.tab!=Tab::Setup=>app.tab=Tab::Uploads,KeyCode::Char('5') if app.tab!=Tab::Setup && !app.connected=>app.tab=Tab::Shares,KeyCode::Char('6') if app.tab!=Tab::Setup && !app.connected=>app.tab=Tab::Ignore,
                KeyCode::Char('r') if app.tab==Tab::Downloads=>app.retry_selected_download().await,
                KeyCode::Char('R') if matches!(app.tab,Tab::Downloads|Tab::Uploads)=>app.refresh().await,
                KeyCode::Char('r') if app.tab!=Tab::Setup && app.tab!=Tab::Search=>app.refresh().await,
                KeyCode::Char(' ') if app.tab==Tab::Search && !app.hits.is_empty()=>{if !app.selected_results.insert(app.selected){app.selected_results.remove(&app.selected);}},
                KeyCode::Char('a') if app.tab==Tab::Search && !app.hits.is_empty()=>app.selected_results=(0..app.hits.len()).collect(),
                KeyCode::Char('f') if app.tab==Tab::Search && !app.hits.is_empty()=>app.download_folder().await,
                KeyCode::Up if app.tab==Tab::Setup=>app.setup_field=app.setup_field.saturating_sub(1),
                KeyCode::Down if app.tab==Tab::Setup=>app.setup_field=(app.setup_field+1).min(if app.setup_mode==1{1}else if app.setup_mode==2{3}else{0}),
                KeyCode::Up if matches!(app.tab,Tab::Downloads|Tab::Uploads)=>app.transfer_selected=app.transfer_selected.saturating_sub(1),
                KeyCode::Down if matches!(app.tab,Tab::Downloads|Tab::Uploads)=>{let rows=if app.tab==Tab::Downloads{&app.downloads}else{&app.uploads};let len=transfer_display_rows(rows,&app.expanded_transfer_folders).len();app.transfer_selected=app.transfer_selected.saturating_add(1).min(len.saturating_sub(1));},
                KeyCode::Up if app.tab==Tab::Ignore=>app.ignore_selected=app.ignore_selected.saturating_sub(1),
                KeyCode::Down if app.tab==Tab::Ignore=>app.ignore_selected=app.ignore_selected.saturating_add(1).min(app.config.ignored_users.len().saturating_sub(1)),
                KeyCode::Up=>app.selected=app.selected.saturating_sub(1),
                KeyCode::Down=>app.selected=app.selected.saturating_add(1).min(app.hits.len().saturating_sub(1)),
                KeyCode::Enter if matches!(app.tab,Tab::Downloads|Tab::Uploads)=>app.toggle_transfer_folder(),
                KeyCode::Enter if app.tab==Tab::Setup && app.setup_mode==1=>{if let Err(e)=save_config(&app.config){app.status=format!("Could not save settings: {e}")}else{app.status="Settings saved; checking slskd…".into();app.refresh().await;if app.connected{app.tab=Tab::Search;}}},
                KeyCode::Enter if app.tab==Tab::Setup && app.setup_mode==2 && app.setup_field<3=>app.setup_field+=1,
                KeyCode::Enter if app.tab==Tab::Setup && app.setup_mode==2=>app.start_local_slskd(),
                KeyCode::Enter=>if app.tab==Tab::Search {if app.hits.is_empty(){app.begin_search()}else{app.download_selected().await}},
                KeyCode::Backspace if app.tab==Tab::Setup && app.setup_mode!=0=>{app.setup_value_mut().pop();},
                KeyCode::Char(c) if app.tab==Tab::Search && !app.help=>{app.input.push(c);app.hits.clear();app.selected_results.clear();},
                KeyCode::Backspace if app.tab==Tab::Search=>{app.input.pop();app.hits.clear();app.selected_results.clear();},
                _=>{}
            }
        }, _=>{} }}
    }
}

fn inside(r:Rect,x:u16,y:u16)->bool{x>=r.x&&x<r.x.saturating_add(r.width)&&y>=r.y&&y<r.y.saturating_add(r.height)}
async fn handle_mouse(t:&Terminal<CrosstermBackend<io::Stdout>>,app:&mut App,m:MouseEvent){
    let size=t.size().unwrap_or_default(); let area=Rect{x:0,y:0,width:size.width,height:size.height};
    let chunks=Layout::default().direction(Direction::Vertical).constraints([Constraint::Length(3),Constraint::Min(5),Constraint::Length(2)]).split(area);
    match m.kind {
        MouseEventKind::ScrollUp|MouseEventKind::ScrollDown=>{
            let down=m.kind==MouseEventKind::ScrollDown;
            if app.tab==Tab::Setup {let max=if app.setup_mode==1{1}else if app.setup_mode==2{3}else{0};app.setup_field=if down{(app.setup_field+1).min(max)}else{app.setup_field.saturating_sub(1)};}
            else if app.tab==Tab::Search {app.selected=if down{app.selected.saturating_add(1).min(app.hits.len().saturating_sub(1))}else{app.selected.saturating_sub(1)};}
            else if app.tab==Tab::Ignore {app.ignore_selected=if down{app.ignore_selected.saturating_add(1).min(app.config.ignored_users.len().saturating_sub(1))}else{app.ignore_selected.saturating_sub(1)};}
            else {let rows=if app.tab==Tab::Downloads{&app.downloads}else{&app.uploads};let len=transfer_display_rows(rows,&app.expanded_transfer_folders).len();app.transfer_selected=if down{app.transfer_selected.saturating_add(1).min(len.saturating_sub(1))}else{app.transfer_selected.saturating_sub(1)};}
        }
        MouseEventKind::Down(MouseButton::Left)=>{
            if inside(chunks[0],m.column,m.row){
                let names:Vec<(Tab,&str)>=if app.connected{vec![(Tab::Search,"Search"),(Tab::Downloads,"Downloads"),(Tab::Uploads,"Uploads"),(Tab::Shares,"Shares"),(Tab::Ignore,"Ignore")]}else{vec![(Tab::Setup,"Setup"),(Tab::Search,"Search"),(Tab::Downloads,"Downloads"),(Tab::Uploads,"Uploads"),(Tab::Shares,"Shares"),(Tab::Ignore,"Ignore")]};
                let mut x=chunks[0].x.saturating_add(2);
                for (tab,name) in names {let end=x.saturating_add(name.len() as u16+2);if m.column>=x.saturating_sub(1)&&m.column<end{app.tab=tab;app.selected=0;app.transfer_selected=0;app.last_mouse_click=None;if matches!(tab,Tab::Downloads|Tab::Uploads){app.refresh().await;}return}x=end.saturating_add(5);}
            }
            if app.tab==Tab::Search {
                let rows=Layout::default().direction(Direction::Vertical).constraints([Constraint::Length(3),Constraint::Min(3)]).split(chunks[1]);
                if inside(rows[0],m.column,m.row){app.last_mouse_click=None;return}
                if inside(rows[1],m.column,m.row)&&m.row>=rows[1].y.saturating_add(2)&&!app.hits.is_empty(){
                    let index=(m.row as usize).saturating_sub(rows[1].y as usize+2);
                    if index<app.hits.len(){
                        app.selected=index;
                        if app.last_mouse_click.is_some_and(|(at,x,y)|at.elapsed()<Duration::from_millis(450)&&x==m.column&&y==m.row){app.selected_results.clear();app.selected_results.insert(index);app.download_selected().await;app.last_mouse_click=None;}
                        else{app.last_mouse_click=Some((Instant::now(),m.column,m.row));}
                    }
                }
            } else if matches!(app.tab,Tab::Downloads|Tab::Uploads) {
                let rows=if app.tab==Tab::Downloads{&app.downloads}else{&app.uploads};let display=transfer_display_rows(rows,&app.expanded_transfer_folders);
                if inside(chunks[1],m.column,m.row)&&m.row>=chunks[1].y.saturating_add(2){let index=(m.row as usize).saturating_sub(chunks[1].y as usize+2);if index<display.len(){app.transfer_selected=index;if matches!(display[index],TransferDisplayRow::Folder{..}){app.toggle_transfer_folder();}}}
            } else if app.tab==Tab::Ignore && inside(chunks[1],m.column,m.row)&&m.row>=chunks[1].y.saturating_add(2){let index=(m.row as usize).saturating_sub(chunks[1].y as usize+2);if index<app.config.ignored_users.len(){app.ignore_selected=index;}
            } else if app.tab==Tab::Setup && app.setup_mode==0 {
                if m.row<=chunks[1].y.saturating_add(4){app.setup_mode=2;app.setup_field=0;}else{app.setup_mode=1;app.setup_field=0;}
            } else if app.tab==Tab::Setup && app.setup_mode!=0 {
                let row=m.row.saturating_sub(chunks[1].y.saturating_add(3)) as usize;
                let max=if app.setup_mode==1{1}else{3};if row<=max{app.setup_field=row;}
            }
        }
        MouseEventKind::Down(MouseButton::Right) if matches!(app.tab,Tab::Downloads|Tab::Uploads)=>{
            let rows=if app.tab==Tab::Downloads{&app.downloads}else{&app.uploads};let display=transfer_display_rows(rows,&app.expanded_transfer_folders);
            if inside(chunks[1],m.column,m.row)&&m.row>=chunks[1].y.saturating_add(2){let index=(m.row as usize).saturating_sub(chunks[1].y as usize+2);if index<display.len(){app.transfer_selected=index;if matches!(display[index],TransferDisplayRow::Folder{..}){app.toggle_transfer_folder();}else{app.remove_selected_transfer().await;}}}
        }
        MouseEventKind::Down(MouseButton::Right) if app.tab==Tab::Ignore=>{let index=(m.row as usize).saturating_sub(chunks[1].y as usize+2);if inside(chunks[1],m.column,m.row)&&index<app.config.ignored_users.len(){app.ignore_selected=index;app.unignore_selected();}}
        _=>{}
    }
}
