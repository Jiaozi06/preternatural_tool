//! Current-user logon task. Only an explicit change in Settings writes to Windows.
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use win_com::core::{Error, Interface, Result, BSTR};
use win_com::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, E_ACCESSDENIED, RPC_E_CHANGED_MODE, VARIANT_FALSE,
};
use win_com::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED,
};
use win_com::Win32::System::TaskScheduler::*;
use win_com::Win32::System::Variant::VARIANT;

const SOURCE: &str = "LvwanMutationToolbox.Logon";
pub const ARG: &str = "--autostart";

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Status {
    Off,
    Current,
    OtherPath,
}

struct Apartment(bool);

impl Apartment {
    fn enter() -> Result<Self> {
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        if hr == RPC_E_CHANGED_MODE {
            return Ok(Self(false));
        }
        hr.ok()?;
        Ok(Self(true))
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

struct Scheduler {
    service: ITaskService,
    root: ITaskFolder,
    name: BSTR,
    user: BSTR,
    _apartment: Apartment,
}

impl Scheduler {
    fn connect() -> Result<Self> {
        let apartment = Apartment::enter()?;
        let empty = VARIANT::default();
        unsafe {
            let service: ITaskService =
                CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER)?;
            service.Connect(&empty, &empty, &empty, &empty)?;
            let root = service.GetFolder(&BSTR::from("\\"))?;
            let domain = service.ConnectedDomain()?;
            let account = service.ConnectedUser()?;
            Ok(Self {
                service,
                root,
                name: format!("绿玩变异工具箱 - {domain} - {account}").into(),
                user: format!(r"{domain}\{account}").into(),
                _apartment: apartment,
            })
        }
    }

    fn existing(&self) -> Result<Option<IRegisteredTask>> {
        unsafe {
            let task = match self.root.GetTask(&self.name) {
                Ok(task) => task,
                Err(e) if e.code() == ERROR_FILE_NOT_FOUND.to_hresult() => return Ok(None),
                Err(e) => return Err(e),
            };
            let mut source = BSTR::new();
            task.Definition()?.RegistrationInfo()?.Source(&mut source)?;
            if source != SOURCE {
                return Err(Error::new(E_ACCESSDENIED, "存在同名的其他任务，未作修改"));
            }
            Ok(Some(task))
        }
    }

    fn definition(&self, exe: &BSTR) -> Result<ITaskDefinition> {
        unsafe {
            let definition = self.service.NewTask(0)?;
            let info = definition.RegistrationInfo()?;
            info.SetSource(&SOURCE.into())?;
            info.SetDescription(
                &"当前用户登录 Windows 时启动绿玩变异工具箱，可在工具箱设置中关闭。".into(),
            )?;
            let principal = definition.Principal()?;
            principal.SetUserId(&self.user)?;
            principal.SetLogonType(TASK_LOGON_INTERACTIVE_TOKEN)?;
            principal.SetRunLevel(TASK_RUNLEVEL_HIGHEST)?;
            let settings = definition.Settings()?;
            settings.SetMultipleInstances(TASK_INSTANCES_IGNORE_NEW)?;
            settings.SetDisallowStartIfOnBatteries(VARIANT_FALSE)?;
            settings.SetStopIfGoingOnBatteries(VARIANT_FALSE)?;
            settings.SetExecutionTimeLimit(&"PT0S".into())?;
            let trigger: ILogonTrigger =
                definition.Triggers()?.Create(TASK_TRIGGER_LOGON)?.cast()?;
            trigger.SetUserId(&self.user)?;
            let action: IExecAction = definition.Actions()?.Create(TASK_ACTION_EXEC)?.cast()?;
            action.SetPath(exe)?;
            action.SetArguments(&ARG.into())?;
            Ok(definition)
        }
    }

    fn apply(&self, exe: &BSTR, change: Option<bool>) -> Result<Status> {
        let existing = self.existing()?;
        unsafe {
            let task = match change {
                Some(false) => {
                    if existing.is_some() {
                        self.root.DeleteTask(&self.name, 0)?;
                    }
                    return Ok(Status::Off);
                }
                Some(true) => {
                    let flags = if existing.is_some() {
                        TASK_UPDATE
                    } else {
                        TASK_CREATE
                    };
                    self.root.RegisterTaskDefinition(
                        &self.name,
                        &self.definition(exe)?,
                        flags.0,
                        &self.user.clone().into(),
                        &VARIANT::default(),
                        TASK_LOGON_INTERACTIVE_TOKEN,
                        &VARIANT::default(),
                    )?
                }
                None => match existing {
                    Some(task) => task,
                    None => return Ok(Status::Off),
                },
            };
            if !task.Enabled()?.as_bool() {
                return Ok(Status::Off);
            }
            let action: IExecAction = task.Definition()?.Actions()?.get_Item(1)?.cast()?;
            let mut path = BSTR::new();
            action.Path(&mut path)?;
            Ok(if &path == exe {
                Status::Current
            } else {
                Status::OtherPath
            })
        }
    }
}

fn executable_path(path: &Path) -> BSTR {
    BSTR::from_wide(&path.as_os_str().encode_wide().collect::<Vec<_>>())
}

pub fn apply(change: Option<bool>) -> std::result::Result<Status, String> {
    let path = std::env::current_exe().map_err(|e| e.to_string())?;
    Scheduler::connect()
        .and_then(|scheduler| scheduler.apply(&executable_path(&path), change))
        .map_err(|e| format!("无法访问 Windows 任务计划程序。{e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_task_is_off_and_reading_does_not_create_it() -> Result<()> {
        let mut scheduler = Scheduler::connect()?;
        scheduler.name = format!("Lvwan-ReadOnly-Test-{}", std::process::id()).into();
        assert_eq!(scheduler.apply(&BSTR::new(), None)?, Status::Off);
        assert!(scheduler.existing()?.is_none());
        Ok(())
    }

    #[test]
    fn logon_definition_targets_only_current_user_and_preserves_the_exact_path() -> Result<()> {
        // Build an in-memory task only. Never register the test harness at logon.
        let scheduler = Scheduler::connect()?;
        let exe = executable_path(Path::new(r"C:\工具 & 游戏\绿玩变异工具箱 v1.exe"));
        let definition = scheduler.definition(&exe)?;
        unsafe {
            let mut source = BSTR::new();
            definition.RegistrationInfo()?.Source(&mut source)?;
            assert_eq!(source, SOURCE);
            let mut level = TASK_RUNLEVEL_LUA;
            definition.Principal()?.RunLevel(&mut level)?;
            assert_eq!(level, TASK_RUNLEVEL_HIGHEST);
            let mut kind = TASK_LOGON_NONE;
            definition.Principal()?.LogonType(&mut kind)?;
            assert_eq!(kind, TASK_LOGON_INTERACTIVE_TOKEN);
            let trigger: ILogonTrigger = definition.Triggers()?.get_Item(1)?.cast()?;
            let mut user = BSTR::new();
            trigger.UserId(&mut user)?;
            assert_eq!(user, scheduler.user);
            let action: IExecAction = definition.Actions()?.get_Item(1)?.cast()?;
            let mut text = BSTR::new();
            action.Path(&mut text)?;
            assert_eq!(text, exe);
            let mut args = BSTR::new();
            action.Arguments(&mut args)?;
            assert_eq!(args, ARG);
        }
        Ok(())
    }
}
