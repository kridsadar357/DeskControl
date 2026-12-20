use std::path::Path;

use anyhow::Result;

pub const HOST_AGENT_IPC_ADDR: &str = "127.0.0.1:7486";

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum HostAgentEventMsg {
    ConsentRequested(crate::net::PendingConsentRequest),
    SessionStarted(crate::net::ActiveHostSessionInfo),
    SessionEnded {
        session_id: u64,
        reason: String,
    },
    Chat {
        session_id: u64,
        chat: rdesk_core::protocol::ChatMessage,
    },
    /// File-transfer notification for the GUI (offer / progress / complete / cancel).
    File {
        session_id: u64,
        msg: rdesk_core::protocol::FileMessage,
    },
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum HostAgentCmdMsg {
    SendChat {
        session_id: u64,
        chat: rdesk_core::protocol::ChatMessage,
    },
    RespondConsent {
        session_id: u64,
        decision: crate::net::ConsentDecision,
    },
    DisconnectAll,
}

#[cfg(windows)]
mod win_impl {
    use super::*;
    use std::ffi::c_void;
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc, OnceLock,
    };
    use std::time::Duration;

    use anyhow::{anyhow, bail, Context};
    use rdesk_core::config::{default_data_dir, load_config, load_or_create_identity};
    use rdesk_core::crypto::generate_otp;
    use tokio::sync::mpsc;
    use windows::core::{w, PCWSTR, PWSTR};
    use windows::Win32::Foundation::{CloseHandle, HANDLE, HMODULE};
    use windows::Win32::Security::{
        DuplicateTokenEx, SecurityImpersonation, SetTokenInformation, TokenPrimary,
        TokenSessionId, TOKEN_ALL_ACCESS,
    };
    use windows::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    use windows::Win32::System::Registry::{
        RegCreateKeyExW, RegSetValueExW, HKEY_LOCAL_MACHINE, KEY_WRITE, REG_DWORD,
        REG_OPTION_NON_VOLATILE,
    };
    use windows::Win32::System::RemoteDesktop::WTSGetActiveConsoleSessionId;
    use windows::Win32::System::Services::{
        ChangeServiceConfig2W, CloseServiceHandle, ControlService, CreateServiceW, DeleteService,
        OpenSCManagerW, OpenServiceW, QueryServiceStatusEx, RegisterServiceCtrlHandlerExW,
        SetServiceStatus, StartServiceCtrlDispatcherW, StartServiceW, SC_ACTION,
        SC_ACTION_RESTART, SC_MANAGER_ALL_ACCESS, SC_STATUS_PROCESS_INFO,
        SERVICE_ALL_ACCESS, SERVICE_AUTO_START, SERVICE_CONFIG_DESCRIPTION,
        SERVICE_CONFIG_FAILURE_ACTIONS, SERVICE_CONTROL_INTERROGATE, SERVICE_CONTROL_SESSIONCHANGE,
        SERVICE_CONTROL_SHUTDOWN, SERVICE_CONTROL_STOP, SERVICE_DESCRIPTIONW,
        SERVICE_ERROR_NORMAL, SERVICE_FAILURE_ACTIONSW, SERVICE_RUNNING, SERVICE_START_PENDING,
        SERVICE_STATUS, SERVICE_STATUS_HANDLE, SERVICE_STOP_PENDING, SERVICE_STATUS_PROCESS, SERVICE_STOPPED,
        SERVICE_TABLE_ENTRYW, SERVICE_WIN32_OWN_PROCESS,
    };
    use windows::Win32::System::Threading::{
        CreateProcessAsUserW, GetCurrentProcess, OpenProcessToken, TerminateProcess,
        CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT, PROCESS_INFORMATION, STARTUPINFOW,
    };
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    const SERVICE_NAME_STR: &str = "rdesk";
    static STOP_SIGNAL: OnceLock<Arc<AtomicBool>> = OnceLock::new();
    static STATUS_HANDLE: OnceLock<isize> = OnceLock::new();

    pub fn run_windows_service() -> Result<()> {
        let mut name_utf16: Vec<u16> = SERVICE_NAME_STR
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let table = [
            SERVICE_TABLE_ENTRYW {
                lpServiceName: PWSTR(name_utf16.as_mut_ptr()),
                lpServiceProc: Some(service_main),
            },
            SERVICE_TABLE_ENTRYW {
                lpServiceName: PWSTR::null(),
                lpServiceProc: None,
            },
        ];
        unsafe {
            StartServiceCtrlDispatcherW(table.as_ptr())
                .context("StartServiceCtrlDispatcherW (must be started by Windows SCM)")?;
        }
        Ok(())
    }

    unsafe extern "system" fn service_ctrl_handler(
        control: u32,
        _event_type: u32,
        _event_data: *mut c_void,
        _context: *mut c_void,
    ) -> u32 {
        match control {
            SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
                if let Some(stop) = STOP_SIGNAL.get() {
                    stop.store(true, Ordering::SeqCst);
                }
                // Only STOP_PENDING here: reporting STOPPED lets the process exit
                // before service_main terminates the host agent, orphaning it.
                // A restarted service then spawns a second agent and the two
                // fight over the same PeerId on the relay.
                report_service_status(SERVICE_STOP_PENDING, 0);
                0
            }
            SERVICE_CONTROL_INTERROGATE | SERVICE_CONTROL_SESSIONCHANGE => 0,
            _ => 0,
        }
    }

    fn report_service_status(state: windows::Win32::System::Services::SERVICE_STATUS_CURRENT_STATE, exit_code: u32) {
        if let Some(&raw_h) = STATUS_HANDLE.get() {
            let h = SERVICE_STATUS_HANDLE(raw_h as *mut c_void);
            let mut st = SERVICE_STATUS {
                dwServiceType: SERVICE_WIN32_OWN_PROCESS,
                dwCurrentState: state,
                dwControlsAccepted: if state == SERVICE_START_PENDING || state == SERVICE_STOP_PENDING {
                    0
                } else {
                    0x0001 | 0x0004 | 0x0080 // STOP | SHUTDOWN | SESSIONCHANGE
                },
                dwWin32ExitCode: exit_code,
                dwServiceSpecificExitCode: 0,
                dwCheckPoint: 0,
                dwWaitHint: 2000,
            };
            unsafe {
                let _ = SetServiceStatus(h, &st);
                let _ = &mut st;
            }
        }
    }

    unsafe extern "system" fn service_main(_argc: u32, _argv: *mut PWSTR) {
        let stop = Arc::new(AtomicBool::new(false));
        let _ = STOP_SIGNAL.set(Arc::clone(&stop));

        if let Ok(h) = RegisterServiceCtrlHandlerExW(
            w!("rdesk"),
            Some(service_ctrl_handler),
            None,
        ) {
            let _ = STATUS_HANDLE.set(h.0 as isize);
        }

        report_service_status(SERVICE_START_PENDING, 0);
        let Some(_svc_guard) = crate::tray::try_acquire_service_instance() else {
            report_service_status(SERVICE_STOPPED, 1);
            return;
        };
        report_service_status(SERVICE_RUNNING, 0);

        let exe_path = std::env::current_exe().unwrap_or_default();
        let mut active_session: Option<u32> = None;
        let mut child_proc: Option<HANDLE> = None;

        while !stop.load(Ordering::Relaxed) {
            let console_sid = WTSGetActiveConsoleSessionId();
            let valid_sid = console_sid != u32::MAX;

            if valid_sid && active_session != Some(console_sid) {
                if let Some(h) = child_proc.take() {
                    let _ = TerminateProcess(h, 0);
                    let _ = CloseHandle(h);
                }
                if let Ok(h) = spawn_agent_in_session(&exe_path, console_sid) {
                    child_proc = Some(h);
                    active_session = Some(console_sid);
                }
            } else if valid_sid && child_proc.is_none() {
                if let Ok(h) = spawn_agent_in_session(&exe_path, console_sid) {
                    child_proc = Some(h);
                    active_session = Some(console_sid);
                }
            } else if let Some(h) = child_proc {
                let mut exit_code = 0u32;
                if windows::Win32::System::Threading::GetExitCodeProcess(h, &mut exit_code).is_ok()
                {
                    if exit_code != 259 {
                        // STILL_ACTIVE == 259
                        let _ = CloseHandle(h);
                        child_proc = None;
                        active_session = None;
                    }
                }
            }

            for _ in 0..10 {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(200));
            }
        }

        if let Some(h) = child_proc.take() {
            let _ = TerminateProcess(h, 0);
            let _ = CloseHandle(h);
        }
        report_service_status(SERVICE_STOPPED, 0);
    }

    unsafe fn spawn_agent_in_session(exe_path: &Path, session_id: u32) -> Result<HANDLE> {
        let mut cur_token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_ALL_ACCESS, &mut cur_token)?;

        let mut dup_token = HANDLE::default();
        let dup_res = DuplicateTokenEx(
            cur_token,
            TOKEN_ALL_ACCESS,
            None,
            SecurityImpersonation,
            TokenPrimary,
            &mut dup_token,
        );
        let _ = CloseHandle(cur_token);
        dup_res?;

        if let Err(e) = SetTokenInformation(
            dup_token,
            TokenSessionId,
            &session_id as *const u32 as *const c_void,
            std::mem::size_of::<u32>() as u32,
        ) {
            let _ = CloseHandle(dup_token);
            return Err(e.into());
        }

        let cmd = format!("\"{}\" --host-agent", exe_path.display());
        let mut cmd_utf16: Vec<u16> = cmd.encode_utf16().chain(std::iter::once(0)).collect();
        let mut desktop_utf16: Vec<u16> = "winsta0\\default\0".encode_utf16().collect();

        let mut si = STARTUPINFOW::default();
        si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
        si.lpDesktop = PWSTR(desktop_utf16.as_mut_ptr());
        let mut pi = PROCESS_INFORMATION::default();

        let res = CreateProcessAsUserW(
            dup_token,
            None,
            PWSTR(cmd_utf16.as_mut_ptr()),
            None,
            None,
            false,
            CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT,
            None,
            None,
            &si,
            &mut pi,
        );
        let _ = CloseHandle(dup_token);
        res?;
        let _ = CloseHandle(pi.hThread);
        // Tie the agent's lifetime to this service process: if the service dies
        // for any reason (crash, kill, SCM stop) the job handle closes and
        // Windows terminates the agent too, so no orphan keeps the PeerId.
        if let Some(job) = agent_job() {
            if let Err(e) = AssignProcessToJobObject(job, pi.hProcess) {
                tracing::warn!("AssignProcessToJobObject failed: {e}");
            }
        }
        Ok(pi.hProcess)
    }

    fn agent_job() -> Option<HANDLE> {
        static JOB: OnceLock<isize> = OnceLock::new();
        let raw = *JOB.get_or_init(|| unsafe {
            let Ok(job) = CreateJobObjectW(None, PCWSTR::null()) else {
                return 0;
            };
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let _ = SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const c_void,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            job.0 as isize
        });
        (raw != 0).then(|| HANDLE(raw as *mut c_void))
    }

    pub fn run_headless_host_agent() -> Result<()> {
        // Never run two agents: both would register the same PeerId and keep
        // kicking each other off the relay ("peer reconnected").
        let Some(_agent_guard) = crate::tray::try_acquire_named_instance(w!("Global\\DeskControlHostAgentSingleton")) else {
            tracing::warn!("another host agent is already running; exiting");
            return Ok(());
        };
        let data_dir = default_data_dir(true);
        let identity = load_or_create_identity(&data_dir)?;
        let config = load_config(&data_dir);
        let otp = generate_otp();

        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()?;

        rt.block_on(async move {
            use std::collections::HashMap;
            use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
            use tokio::net::TcpListener;

            let (host_tx, mut host_rx) = mpsc::unbounded_channel();
            let (viewer_tx, _viewer_rx) = mpsc::unbounded_channel();
            let net = crate::net::spawn_network_engine(
                &tokio::runtime::Handle::current(),
                identity,
                config,
                otp,
                host_tx,
                viewer_tx,
                Arc::new(|| {}),
            );

            let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<HostAgentCmdMsg>();
            let (conn_tx, mut conn_rx) =
                mpsc::unbounded_channel::<mpsc::UnboundedSender<HostAgentEventMsg>>();

            match TcpListener::bind(HOST_AGENT_IPC_ADDR).await {
                Ok(listener) => {
                    tracing::info!("rdesk host-agent IPC listening on {}", HOST_AGENT_IPC_ADDR);
                    tokio::spawn(async move {
                        while let Ok((stream, _)) = listener.accept().await {
                            let (read_half, mut write_half) = stream.into_split();
                            let (ev_tx, mut ev_rx) =
                                mpsc::unbounded_channel::<HostAgentEventMsg>();
                            if conn_tx.send(ev_tx).is_err() {
                                break;
                            }
                            tokio::spawn(async move {
                                while let Some(msg) = ev_rx.recv().await {
                                    if let Ok(mut line) = serde_json::to_string(&msg) {
                                        line.push('\n');
                                        if write_half.write_all(line.as_bytes()).await.is_err() {
                                            break;
                                        }
                                    }
                                }
                            });
                            let cmd_tx_c = cmd_tx.clone();
                            tokio::spawn(async move {
                                let mut lines = BufReader::new(read_half).lines();
                                while let Ok(Some(line)) = lines.next_line().await {
                                    if let Ok(cmd) = serde_json::from_str::<HostAgentCmdMsg>(&line) {
                                        if cmd_tx_c.send(cmd).is_err() {
                                            break;
                                        }
                                    }
                                }
                            });
                        }
                    });
                }
                Err(e) => {
                    tracing::warn!(
                        "failed to bind host-agent IPC on {}: {:#}",
                        HOST_AGENT_IPC_ADDR,
                        e
                    );
                }
            }

            let mut active_sessions: Vec<crate::net::ActiveHostSessionInfo> = Vec::new();
            let mut session_chats: HashMap<u64, Vec<rdesk_core::protocol::ChatMessage>> =
                HashMap::new();
            let mut gui_clients: Vec<mpsc::UnboundedSender<HostAgentEventMsg>> = Vec::new();

            let broadcast =
                |clients: &mut Vec<mpsc::UnboundedSender<HostAgentEventMsg>>,
                 msg: HostAgentEventMsg| {
                    clients.retain(|tx| tx.send(msg.clone()).is_ok());
                };

            tracing::info!("rdesk host-agent running in session (service mode)");
            loop {
                tokio::select! {
                    maybe_ev = host_rx.recv() => {
                        let Some(ev) = maybe_ev else { break; };
                        match ev {
                            crate::net::HostEvent::ConsentRequested(req) => {
                                gui_clients.retain(|tx| !tx.is_closed());
                                if gui_clients.is_empty() {
                                    // Security requirement: headless service without desktop consent UI never auto-accepts attended mode
                                    net.respond_consent(
                                        req.session_id,
                                        crate::net::ConsentDecision::Deny(
                                            "unattended password required when no desktop user session is active"
                                                .into(),
                                        ),
                                    );
                                } else {
                                    broadcast(&mut gui_clients, HostAgentEventMsg::ConsentRequested(req));
                                }
                            }
                            crate::net::HostEvent::SessionStarted(info) => {
                                if !active_sessions.iter().any(|s| s.session_id == info.session_id) {
                                    active_sessions.push(info.clone());
                                }
                                broadcast(&mut gui_clients, HostAgentEventMsg::SessionStarted(info));
                            }
                            crate::net::HostEvent::SessionEnded { session_id, reason } => {
                                active_sessions.retain(|s| s.session_id != session_id);
                                session_chats.remove(&session_id);
                                broadcast(
                                    &mut gui_clients,
                                    HostAgentEventMsg::SessionEnded { session_id, reason },
                                );
                            }
                            crate::net::HostEvent::SessionMessage {
                                session_id,
                                msg: rdesk_core::protocol::SessionMessage::File(fm),
                            } => {
                                broadcast(&mut gui_clients, HostAgentEventMsg::File { session_id, msg: fm });
                            }
                            crate::net::HostEvent::SessionMessage { session_id, msg } => {
                                if let rdesk_core::protocol::SessionMessage::Chat(chat) = msg {
                                    let entry = session_chats.entry(session_id).or_default();
                                    entry.push(chat.clone());
                                    if entry.len() > 200 {
                                        let drain_n = entry.len() - 200;
                                        entry.drain(0..drain_n);
                                    }
                                    broadcast(&mut gui_clients, HostAgentEventMsg::Chat { session_id, chat });
                                }
                            }
                            _ => {}
                        }
                    }
                    Some(new_tx) = conn_rx.recv() => {
                        let mut ok = true;
                        for info in &active_sessions {
                            if new_tx.send(HostAgentEventMsg::SessionStarted(info.clone())).is_err() {
                                ok = false;
                                break;
                            }
                        }
                        if ok {
                            for (sid, chats) in &session_chats {
                                for chat in chats {
                                    if new_tx.send(HostAgentEventMsg::Chat {
                                        session_id: *sid,
                                        chat: chat.clone(),
                                    }).is_err() {
                                        ok = false;
                                        break;
                                    }
                                }
                                if !ok {
                                    break;
                                }
                            }
                        }
                        if ok {
                            gui_clients.push(new_tx);
                        }
                    }
                    Some(cmd) = cmd_rx.recv() => {
                        match cmd {
                            HostAgentCmdMsg::SendChat { session_id, chat } => {
                                let entry = session_chats.entry(session_id).or_default();
                                entry.push(chat.clone());
                                if entry.len() > 200 {
                                    let drain_n = entry.len() - 200;
                                    entry.drain(0..drain_n);
                                }
                                net.send_host_message(
                                    session_id,
                                    rdesk_core::protocol::SessionMessage::Chat(chat),
                                );
                            }
                            HostAgentCmdMsg::RespondConsent { session_id, decision } => {
                                net.respond_consent(session_id, decision);
                            }
                            HostAgentCmdMsg::DisconnectAll => {
                                net.disconnect_all_host_sessions();
                            }
                        }
                    }
                }
            }
        });
        Ok(())
    }

    pub fn install_windows_service(sync_from_dir: Option<&Path>) -> Result<()> {
        let service_dir = default_data_dir(true);
        std::fs::create_dir_all(&service_dir)?;
        if let Some(src) = sync_from_dir {
            // Make sure the user's identity exists before syncing. Otherwise
            // (e.g. installer runs --install-service before the GUI was ever
            // opened) the service would mint its own ID while the GUI later
            // shows a different one that nobody hosts -> "Peer offline".
            if let Err(e) = rdesk_core::config::load_or_create_identity(src) {
                tracing::warn!("could not create user identity in {}: {e:#}", src.display());
            }
            for file in ["identity.json", "config.json"] {
                let src_f = src.join(file);
                let dst_f = service_dir.join(file);
                if src_f.exists() {
                    let _ = std::fs::copy(&src_f, &dst_f);
                }
            }
        }

        // Enable SoftwareSASGeneration policy so SendSAS works for Ctrl+Alt+Del
        unsafe {
            let mut hkey = Default::default();
            if RegCreateKeyExW(
                HKEY_LOCAL_MACHINE,
                w!("SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Policies\\System"),
                0,
                None,
                REG_OPTION_NON_VOLATILE,
                KEY_WRITE,
                None,
                &mut hkey,
                None,
            )
            .is_ok()
            {
                let val: u32 = 1;
                let bytes = val.to_le_bytes();
                let _ = RegSetValueExW(hkey, w!("SoftwareSASGeneration"), 0, REG_DWORD, Some(&bytes));
            }
        }

        let exe_path = std::env::current_exe()?;
        let bin_path = format!("\"{}\" --service", exe_path.display());
        let bin_utf16: Vec<u16> = bin_path.encode_utf16().chain(std::iter::once(0)).collect();

        unsafe {
            let scm = OpenSCManagerW(None, None, SC_MANAGER_ALL_ACCESS)
                .context("OpenSCManagerW failed (run as Administrator)")?;

            let svc_handle = match OpenServiceW(scm, w!("rdesk"), SERVICE_ALL_ACCESS) {
                Ok(h) => h,
                Err(_) => CreateServiceW(
                    scm,
                    w!("rdesk"),
                    w!("rdesk Remote Desktop Service"),
                    SERVICE_ALL_ACCESS,
                    SERVICE_WIN32_OWN_PROCESS,
                    SERVICE_AUTO_START,
                    SERVICE_ERROR_NORMAL,
                    PCWSTR(bin_utf16.as_ptr()),
                    None,
                    None,
                    None,
                    None,
                    None,
                )
                .context("CreateServiceW failed")?,
            };

            let mut desc_utf16: Vec<u16> = "rdesk encrypted remote desktop host service\0"
                .encode_utf16()
                .collect();
            let desc = SERVICE_DESCRIPTIONW {
                lpDescription: PWSTR(desc_utf16.as_mut_ptr()),
            };
            let _ = ChangeServiceConfig2W(
                svc_handle,
                SERVICE_CONFIG_DESCRIPTION,
                Some(&desc as *const _ as *const c_void),
            );

            let mut actions = [
                SC_ACTION {
                    Type: SC_ACTION_RESTART,
                    Delay: 3000,
                },
                SC_ACTION {
                    Type: SC_ACTION_RESTART,
                    Delay: 5000,
                },
            ];
            let failure = SERVICE_FAILURE_ACTIONSW {
                dwResetPeriod: 86400,
                lpRebootMsg: PWSTR::null(),
                lpCommand: PWSTR::null(),
                cActions: actions.len() as u32,
                lpsaActions: actions.as_mut_ptr(),
            };
            let _ = ChangeServiceConfig2W(
                svc_handle,
                SERVICE_CONFIG_FAILURE_ACTIONS,
                Some(&failure as *const _ as *const c_void),
            );

            // The host agent reads config.json / identity.json only at start-up,
            // so a "sync" into an already running service must restart it or the
            // new settings (e.g. the unattended password) never take effect.
            let mut status = SERVICE_STATUS::default();
            if ControlService(svc_handle, SERVICE_CONTROL_STOP, &mut status).is_ok() {
                for _ in 0..50 {
                    let mut ssp = SERVICE_STATUS_PROCESS::default();
                    let mut needed = 0u32;
                    let ok = QueryServiceStatusEx(
                        svc_handle,
                        SC_STATUS_PROCESS_INFO,
                        Some(std::slice::from_raw_parts_mut(
                            &mut ssp as *mut _ as *mut u8,
                            std::mem::size_of::<SERVICE_STATUS_PROCESS>(),
                        )),
                        &mut needed,
                    )
                    .is_ok();
                    if !ok || ssp.dwCurrentState == SERVICE_STOPPED {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(200));
                }
            }
            if let Err(e) = StartServiceW(svc_handle, None) {
                tracing::warn!("StartServiceW failed: {e}");
            }
            let _ = CloseServiceHandle(svc_handle);
            let _ = CloseServiceHandle(scm);
        }
        Ok(())
    }

    pub fn uninstall_windows_service() -> Result<()> {
        unsafe {
            let scm = OpenSCManagerW(None, None, SC_MANAGER_ALL_ACCESS)
                .context("OpenSCManagerW failed (run as Administrator)")?;
            let svc = OpenServiceW(scm, w!("rdesk"), SERVICE_ALL_ACCESS)
                .context("rdesk service is not installed")?;
            let mut status = SERVICE_STATUS::default();
            let _ = ControlService(svc, SERVICE_CONTROL_STOP, &mut status);
            let del_res = DeleteService(svc);
            let _ = CloseServiceHandle(svc);
            let _ = CloseServiceHandle(scm);
            del_res.context("DeleteService failed")?;
        }
        Ok(())
    }

    pub fn is_service_installed_and_running() -> (bool, bool) {
        unsafe {
            let Ok(scm) = OpenSCManagerW(None, None, 0x0001 /* SC_MANAGER_CONNECT */) else {
                return (false, false);
            };
            let Ok(svc) = OpenServiceW(scm, w!("rdesk"), 0x0004 /* SERVICE_QUERY_STATUS */) else {
                let _ = CloseServiceHandle(scm);
                return (false, false);
            };
            let mut ssp = SERVICE_STATUS_PROCESS::default();
            let mut needed = 0u32;
            let running = QueryServiceStatusEx(
                svc,
                SC_STATUS_PROCESS_INFO,
                Some(std::slice::from_raw_parts_mut(
                    &mut ssp as *mut _ as *mut u8,
                    std::mem::size_of::<SERVICE_STATUS_PROCESS>(),
                )),
                &mut needed,
            )
            .is_ok()
                && ssp.dwCurrentState == SERVICE_RUNNING;
            let _ = CloseServiceHandle(svc);
            let _ = CloseServiceHandle(scm);
            (true, running)
        }
    }

    pub fn launch_elevated_service_action(install: bool, sync_dir: &Path) -> Result<()> {
        let exe = std::env::current_exe()?;
        let exe_w: Vec<u16> = exe
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let params = if install {
            format!("--install-service --sync-dir \"{}\"", sync_dir.display())
        } else {
            "--uninstall-service".to_string()
        };
        let params_w: Vec<u16> = params.encode_utf16().chain(std::iter::once(0)).collect();
        let ret = unsafe {
            ShellExecuteW(
                None,
                w!("runas"),
                PCWSTR(exe_w.as_ptr()),
                PCWSTR(params_w.as_ptr()),
                None,
                SW_SHOWNORMAL,
            )
        };
        if (ret.0 as isize) <= 32 {
            bail!("UAC elevation cancelled or failed (ShellExecuteW={})", ret.0 as isize);
        }
        let _ = (HMODULE::default(), anyhow!(""));
        Ok(())
    }
}

#[cfg(not(windows))]
mod win_impl {
    use super::*;
    pub fn run_windows_service() -> Result<()> {
        Ok(())
    }
    pub fn run_headless_host_agent() -> Result<()> {
        Ok(())
    }
    pub fn install_windows_service(_sync_from_dir: Option<&Path>) -> Result<()> {
        Ok(())
    }
    pub fn uninstall_windows_service() -> Result<()> {
        Ok(())
    }
    pub fn is_service_installed_and_running() -> (bool, bool) {
        (false, false)
    }
    pub fn launch_elevated_service_action(_install: bool, _sync_dir: &Path) -> Result<()> {
        Ok(())
    }
}

pub use win_impl::{
    install_windows_service, is_service_installed_and_running, launch_elevated_service_action,
    run_headless_host_agent, run_windows_service, uninstall_windows_service,
};
