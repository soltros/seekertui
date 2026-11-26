use anyhow::{anyhow, Context, Result};
use clap::Parser;
use crossterm::{event::{self, Event, KeyCode, KeyEventKind}, execute, terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen}};
use ratatui::{backend::CrosstermBackend, layout::{Constraint, Direction, Layout, Rect}, style::{Color, Modifier, Style}, text::{Line, Span}, widgets::{Block, Borders, Cell, Clear, Paragraph, Row, Table, Tabs, Wrap}, Frame, Terminal};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{fs, io, path::PathBuf, time::Duration};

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
struct Config { url: String, api_key: String }

#[derive(Clone)]
struct SearchHit { user: String, path: String, size: u64, bitrate: String, length: String, search_id: String }
#[derive(Clone)]
struct Transfer { user: String, path: String, size: u64, state: String, percent: String, direction: String }

#[derive(PartialEq, Clone, Copy)]
enum Tab { Setup, Search, Downloads, Uploads, Shares }
struct App {
    tab: Tab, input: String, hits: Vec<SearchHit>, downloads: Vec<Transfer>, uploads: Vec<Transfer>, selected: usize,
    status: String, busy: bool, help: bool, connected: bool, config: Config, client: reqwest::Client, setup_field: usize,
}

fn config_path() -> Result<PathBuf> {
    let dirs = directories::ProjectDirs::from("org", "seekertui", "seekertui").context("cannot locate config directory")?;
    fs::create_dir_all(dirs.config_dir())?;
    Ok(dirs.config_dir().join("config.json"))
}
fn read_config() -> Result<Config> {
    let path = config_path()?;
    if path.exists() { return Ok(serde_json::from_slice(&fs::read(path)?)?); }
    Ok(Config { url: "http://127.0.0.1:5030".into(), api_key: String::new() })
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
        let url = format!("{}/api/v0{}", self.config.url.trim_end_matches('/'), path);
        let mut req = self.client.request(method, url).header("X-API-Key", &self.config.api_key);
        if let Some(v) = body { req = req.json(&v); }
        let resp = req.send().await.context("Could not reach slskd")?;
        let status = resp.status();
        let bytes = resp.bytes().await?;
        if !status.is_success() { return Err(anyhow!("slskd returned {status}: {}", String::from_utf8_lossy(&bytes))); }
        if bytes.is_empty() { return Ok(Value::Null); }
        Ok(serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }
    async fn refresh(&mut self) {
        self.busy = true;
        let connected = self.api("/application").send().await.map(|r| r.status().is_success()).unwrap_or(false);
        self.connected = connected;
        if connected {
            if self.tab == Tab::Downloads { self.load_transfers(false).await; }
            if self.tab == Tab::Uploads { self.load_transfers(true).await; }
            self.status = "Connected to slskd".into();
        } else { self.status = "Can't reach slskd. Check connection settings and API key.".into(); }
        self.busy = false;
    }
    async fn search(&mut self) {
        let q = self.input.trim().to_owned(); if q.is_empty() { return; }
        self.busy = true; self.hits.clear();
        let res = self.request(reqwest::Method::POST, "/searches", Some(json!({"searchText":q,"fileLimit":500,"responseLimit":100,"searchTimeout":10000}))).await;
        let id = res.ok().and_then(|v| v.get("id").or_else(|| v.get("searchId")).and_then(Value::as_str).map(str::to_owned));
        if let Some(id) = id {
            self.status = format!("Searching for {q}…");
            // Poll a few times; slskd aggregates peer responses asynchronously.
            for _ in 0..6 {
                tokio::time::sleep(Duration::from_millis(900)).await;
                if let Ok(v) = self.request(reqwest::Method::GET, &format!("/searches/{id}"), None).await {
                    self.hits = parse_hits(&v, &id);
                    if !self.hits.is_empty() { break; }
                }
            }
            self.status = format!("{} result(s) for {q}", self.hits.len());
        } else { self.status = "Search failed. Verify slskd and its API key.".into(); }
        self.busy = false; self.selected = 0;
    }
    async fn download_selected(&mut self) {
        let Some(hit) = self.hits.get(self.selected).cloned() else { return; };
        let res = self.request(reqwest::Method::POST, &format!("/transfers/downloads/{}", url_encode(&hit.user)), Some(json!([{"filename":hit.path}]))).await;
        self.status = if res.is_ok() { format!("Queued {}", hit.path) } else { "Could not queue download; check the slskd API version.".into() };
    }
    async fn load_transfers(&mut self, upload: bool) {
        let path = if upload { "/transfers/uploads" } else { "/transfers/downloads" };
        match self.request(reqwest::Method::GET, path, None).await {
            Ok(v) => { let rows = parse_transfers(&v, if upload {"Upload"} else {"Download"}); if upload {self.uploads=rows} else {self.downloads=rows}; }
            Err(e) => self.status = format!("Transfer list unavailable: {e}"),
        }
    }
}
fn url_encode(s: &str) -> String { s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect() }
fn values(v: &Value) -> Vec<&Value> {
    if let Some(a)=v.as_array(){return a.iter().collect()}
    for k in ["responses","files","items","transfers","downloads","uploads"] { if let Some(a)=v.get(k).and_then(Value::as_array){return a.iter().collect()} }
    Vec::new()
}
fn parse_hits(v: &Value, id: &str) -> Vec<SearchHit> {
    let mut out=Vec::new();
    let groups = v.get("responses").and_then(Value::as_array).cloned().unwrap_or_default();
    for g in groups {
        let user=g.get("username").or_else(||g.get("user")).and_then(Value::as_str).unwrap_or("?").to_owned();
        let files=g.get("files").and_then(Value::as_array).cloned().unwrap_or_default();
        for f in files { let path=f.get("filename").or_else(||f.get("path")).and_then(Value::as_str).unwrap_or("").to_owned(); if path.is_empty(){continue}
            out.push(SearchHit{user:user.clone(),path,size:f.get("size").and_then(Value::as_u64).unwrap_or(0),bitrate:f.get("bitRate").or_else(||f.get("bitrate")).map(display_value).unwrap_or_default(),length:f.get("length").map(display_value).unwrap_or_default(),search_id:id.into()}); }
    }
    if out.is_empty() { for x in values(v) { let path=x.get("filename").or_else(||x.get("path")).and_then(Value::as_str).unwrap_or("").to_owned(); if path.is_empty(){continue} out.push(SearchHit{user:x.get("username").or_else(||x.get("user")).and_then(Value::as_str).unwrap_or("?").into(),path,size:x.get("size").and_then(Value::as_u64).unwrap_or(0),bitrate:String::new(),length:String::new(),search_id:id.into()}); } }
    out
}
fn parse_transfers(v:&Value,dir:&str)->Vec<Transfer>{ values(v).into_iter().map(|x|Transfer{user:x.get("username").or_else(||x.get("user")).and_then(Value::as_str).unwrap_or("?").into(),path:x.get("filename").or_else(||x.get("path")).and_then(Value::as_str).unwrap_or("?").into(),size:x.get("size").and_then(Value::as_u64).unwrap_or(0),state:x.get("state").or_else(||x.get("status")).map(display_value).unwrap_or_else(||"Queued".into()),percent:x.get("percentComplete").or_else(||x.get("percent")).map(display_value).unwrap_or_default(),direction:dir.into()}).collect() }
fn display_value(v:&Value)->String { v.as_str().map(str::to_owned).unwrap_or_else(||v.to_string()) }
fn human_size(n:u64)->String { if n==0{return "—".into()} let units=["B","KiB","MiB","GiB","TiB"]; let mut x=n as f64; let mut i=0; while x>=1024. && i<units.len()-1 {x/=1024.;i+=1} format!("{x:.1} {}",units[i]) }
fn centered(area:Rect,w:u16,h:u16)->Rect { Rect{x:area.x.saturating_add(area.width.saturating_sub(w)/2),y:area.y.saturating_add(area.height.saturating_sub(h)/2),width:w.min(area.width),height:h.min(area.height)} }
fn draw(f:&mut Frame,app:&App) {
    let chunks=Layout::default().direction(Direction::Vertical).constraints([Constraint::Length(3),Constraint::Min(5),Constraint::Length(2)]).split(f.area());
    let names=["Setup","Search","Downloads","Uploads","Shares"];
    let selected=match app.tab {Tab::Setup=>0,Tab::Search=>1,Tab::Downloads=>2,Tab::Uploads=>3,Tab::Shares=>4};
    let tabs=Tabs::new(names.iter().map(|x|Line::from(*x))).select(selected).block(Block::default().borders(Borders::ALL).title(" SEEKERTUI ")).highlight_style(Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)); f.render_widget(tabs,chunks[0]);
    match app.tab {
        Tab::Setup=>draw_setup(f,app,chunks[1]),
        Tab::Search=>draw_search(f,app,chunks[1]),
        Tab::Downloads=>draw_transfers(f,&app.downloads,"Downloads",chunks[1]),
        Tab::Uploads=>draw_transfers(f,&app.uploads,"Uploads",chunks[1]),
        Tab::Shares=>{let text=vec![Line::from("Shares are configured and served by slskd."),Line::from("Use slskd's share roots to choose what you make available."),Line::from("This client does not expose chat, rooms, messaging, profiles, or user browsing.")]; f.render_widget(Paragraph::new(text).block(Block::default().borders(Borders::ALL).title(" Shared files ")).wrap(Wrap{trim:true}),chunks[1]);}
    }
    let state=if app.busy{"working"}else if app.connected{"online"}else{"offline"};
    let footer=Line::from(vec![Span::styled(format!(" {state} "),Style::default().fg(if app.connected{Color::Green}else{Color::Red})),Span::raw(format!("{}   [1-5] sections  [/] search  [Enter] select  [r] refresh  [?] help  [q] quit",app.status))]); f.render_widget(Paragraph::new(footer),chunks[2]);
    if app.help {let area=centered(f.area(),62,17); f.render_widget(Clear,area); f.render_widget(Paragraph::new("Keyboard help\n\n1–4 / Tab   Switch section\n/             Focus search\nEnter         Search / queue selected result\n↑ / ↓         Select result or transfer\nr             Refresh current view\nEsc           Clear input or close help\n?             Toggle help\nq             Quit\n\nThe interface has no social features.").block(Block::default().title(" Help ").borders(Borders::ALL)).wrap(Wrap{trim:false}),area);}
}
fn draw_setup(f:&mut Frame,app:&App,area:Rect) {
    let lines=vec![
        Line::from(Span::styled("One-time setup",Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD))),
        Line::from("1. Install and start slskd on this PC (or enter the address of one already running)."),
        Line::from("   Setup guide and downloads: https://slskd.org/") ,
        Line::from("2. Open slskd in your browser and configure your Soulseek login + shared folders."),
        Line::from("3. Create an API key in slskd's settings, then paste it below."),
        Line::from("4. Save and test. The key stays in this PC's private seekertui config."),
        Line::from(""),
        Line::from(format!("slskd URL:   {}{}",if app.setup_field==0{"> "}else{"  "},app.config.url)),
        Line::from(format!("API key:     {}{}",if app.setup_field==1{"> "}else{"  "},if app.config.api_key.is_empty(){"(not set)".to_owned()}else{"•".repeat(app.config.api_key.len().min(32))})),
        Line::from(""),
        Line::from("Tab / ↑↓ switch field · type to edit · Backspace deletes · Enter saves and tests"),
        Line::from("Use the Search tab when connection status says online."),
    ];
    f.render_widget(Paragraph::new(lines).block(Block::default().borders(Borders::ALL).title(" Getting started ")).wrap(Wrap{trim:false}),area);
}
fn draw_search(f:&mut Frame,app:&App,area:Rect) {
    let rows=Layout::default().direction(Direction::Vertical).constraints([Constraint::Length(3),Constraint::Min(3)]).split(area);
    f.render_widget(Paragraph::new(format!(" {}",app.input)).style(Style::default().fg(Color::White)).block(Block::default().borders(Borders::ALL).title(" Search Soulseek ")),rows[0]);
    let header=Row::new(["User","File","Size","Bitrate","Length"]).style(Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD));
    let data=app.hits.iter().map(|h|Row::new(vec![Cell::from(h.user.clone()),Cell::from(h.path.clone()),Cell::from(human_size(h.size)),Cell::from(h.bitrate.clone()),Cell::from(h.length.clone())]));
    let widths=[Constraint::Length(18),Constraint::Min(24),Constraint::Length(10),Constraint::Length(10),Constraint::Length(8)];
    let t=Table::new(data,widths).header(header).row_highlight_style(Style::default().bg(Color::DarkGray).fg(Color::White)).block(Block::default().borders(Borders::ALL).title(format!(" Results ({}) ",app.hits.len())));
    let mut state=ratatui::widgets::TableState::default(); if !app.hits.is_empty(){state.select(Some(app.selected.min(app.hits.len()-1)));} f.render_stateful_widget(t,rows[1],&mut state);
}
fn draw_transfers(f:&mut Frame,rows:&[Transfer],title:&str,area:Rect) {
    let header=Row::new(["User","File","Size","State","Progress"]).style(Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD));
    let data=rows.iter().map(|t|Row::new(vec![Cell::from(t.user.clone()),Cell::from(t.path.clone()),Cell::from(human_size(t.size)),Cell::from(t.state.clone()),Cell::from(t.percent.clone())]));
    let table=Table::new(data,[Constraint::Length(18),Constraint::Min(24),Constraint::Length(10),Constraint::Length(18),Constraint::Length(10)]).header(header).block(Block::default().borders(Borders::ALL).title(format!(" {title} ({}) ",rows.len())));
    f.render_widget(table,area);
}

#[tokio::main]
async fn main()->Result<()> {
    let args=Args::parse(); let mut config=read_config()?; if let Some(u)=args.url {config.url=u} if let Some(k)=args.api_key {config.api_key=k} save_config(&config)?;
    let client=reqwest::Client::builder().timeout(Duration::from_secs(12)).build()?;
    let first=if config.api_key.is_empty(){Tab::Setup}else{Tab::Search};
    let mut app=App{tab:first,input:String::new(),hits:vec![],downloads:vec![],uploads:vec![],selected:0,status:"Configure slskd to get started".into(),busy:false,help:false,connected:false,config,client,setup_field:0};
    enable_raw_mode()?; let mut stdout=io::stdout(); execute!(stdout,EnterAlternateScreen)?; let backend=CrosstermBackend::new(stdout); let mut terminal=Terminal::new(backend)?;
    let result=run(&mut terminal,&mut app).await;
    disable_raw_mode()?; execute!(terminal.backend_mut(),LeaveAlternateScreen)?; terminal.show_cursor()?; result
}
async fn run(t:&mut Terminal<CrosstermBackend<io::Stdout>>,app:&mut App)->Result<()> {
    loop {
        t.draw(|f|draw(f,app))?;
        if event::poll(Duration::from_millis(150))? { if let Event::Key(k)=event::read()? {if k.kind!=KeyEventKind::Press{continue}
            match k.code {
                KeyCode::Char('q')=>return Ok(()), KeyCode::Char('?')=>app.help=!app.help,
                KeyCode::Esc=>{app.help=false;app.input.clear();}, KeyCode::Tab=>{if app.tab==Tab::Setup {app.setup_field=(app.setup_field+1)%2;} else {app.tab=match app.tab{Tab::Setup=>Tab::Search,Tab::Search=>Tab::Downloads,Tab::Downloads=>Tab::Uploads,Tab::Uploads=>Tab::Shares,Tab::Shares=>Tab::Setup};app.selected=0;app.refresh().await;}},
                KeyCode::Char('c') if k.modifiers.contains(crossterm::event::KeyModifiers::CONTROL)=>return Ok(()),
                KeyCode::Char(c) if app.tab==Tab::Setup=>{let field=if app.setup_field==0{&mut app.config.url}else{&mut app.config.api_key};field.push(c);},
                KeyCode::Char('/')=>{app.tab=Tab::Search;},
                KeyCode::Char('1')=>app.tab=Tab::Setup,KeyCode::Char('2')=>app.tab=Tab::Search,KeyCode::Char('3')=>app.tab=Tab::Downloads,KeyCode::Char('4')=>app.tab=Tab::Uploads,KeyCode::Char('5')=>app.tab=Tab::Shares,
                KeyCode::Char('r') if app.tab!=Tab::Setup=>app.refresh().await,
                KeyCode::Up if app.tab==Tab::Setup=>app.setup_field=app.setup_field.saturating_sub(1),
                KeyCode::Down if app.tab==Tab::Setup=>app.setup_field=(app.setup_field+1).min(1),
                KeyCode::Up=>app.selected=app.selected.saturating_sub(1),
                KeyCode::Down=>app.selected=app.selected.saturating_add(1).min(app.hits.len().saturating_sub(1)),
                KeyCode::Enter if app.tab==Tab::Setup=>{if let Err(e)=save_config(&app.config){app.status=format!("Could not save settings: {e}")}else{app.status="Settings saved; checking slskd…".into();app.refresh().await;}},
                KeyCode::Enter=>if app.tab==Tab::Search {if app.hits.is_empty(){app.search().await}else{app.download_selected().await}},
                KeyCode::Backspace if app.tab==Tab::Setup=>{let field=if app.setup_field==0{&mut app.config.url}else{&mut app.config.api_key};field.pop();},
                KeyCode::Char(c) if app.tab==Tab::Search && !app.help=>app.input.push(c),
                KeyCode::Backspace if app.tab==Tab::Search=>{app.input.pop();},
                _=>{}
            }
        }}
    }
}
