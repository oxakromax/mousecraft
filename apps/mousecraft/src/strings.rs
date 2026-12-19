//! Every user-facing string, in English and Spanish.
//!
//! The language comes from `LC_ALL`, then `LC_MESSAGES`, then `LANG`, then, on
//! Windows, the user's locale; anything that does not start with `es` is English.

use mousecraft_core::config::{KeyMode, ScrollDirection, ScrollMode};
use mousecraft_core::{Button, Key};

use crate::backend::BackendError;
use crate::model::{ActionKind, Invalid, Place, StepKind};
use crate::service::StartError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    En,
    Es,
}

impl Lang {
    pub fn from_env() -> Self {
        Self::from_vars(|name| std::env::var(name).ok(), system_locale)
    }

    fn from_vars(
        var: impl Fn(&str) -> Option<String>,
        system: impl FnOnce() -> Option<String>,
    ) -> Self {
        let value = ["LC_ALL", "LC_MESSAGES", "LANG"]
            .into_iter()
            .find_map(|name| var(name).filter(|v| !v.is_empty()))
            .or_else(system)
            .unwrap_or_default();
        if value.to_ascii_lowercase().starts_with("es") {
            Lang::Es
        } else {
            Lang::En
        }
    }
}

/// The user's locale, such as `es-CL`. Windows does not set `LANG`.
#[cfg(windows)]
fn system_locale() -> Option<String> {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetUserDefaultLocaleName(name: *mut u16, capacity: i32) -> i32;
    }
    // LOCALE_NAME_MAX_LENGTH
    let mut name = [0u16; 85];
    // SAFETY: the buffer is valid for the capacity passed.
    let length = unsafe { GetUserDefaultLocaleName(name.as_mut_ptr(), name.len() as i32) };
    // The length counts the terminating zero; 0 means failure.
    let length = usize::try_from(length).ok()?.checked_sub(1)?;
    name.get(..length).map(String::from_utf16_lossy)
}

#[cfg(not(windows))]
fn system_locale() -> Option<String> {
    None
}

macro_rules! strings {
    ($($name:ident: $en:expr, $es:expr;)*) => {
        impl Lang {
            $(pub fn $name(self) -> &'static str {
                match self {
                    Lang::En => $en,
                    Lang::Es => $es,
                }
            })*
        }
    };
}

strings! {
    window_title: "mousecraft settings", "Ajustes de mousecraft";
    profiles: "Profiles", "Perfiles";
    add_profile: "Add app…", "Añadir app…";
    duplicate: "Duplicate", "Duplicar";
    delete: "Delete", "Eliminar";
    enabled: "Enabled", "Activado";
    inherit_default: "Inherit from Default", "Heredar de Default";
    profile_name: "Profile name", "Nombre del perfil";
    applies_to: "Applies to", "Se aplica a";
    new_profile_title: "New app profile", "Nuevo perfil de app";
    recent_apps: "Recently used apps", "Apps usadas hace poco";
    no_recent_apps: "No recent apps. Fill in the fields below.", "No hay apps recientes. Completa los campos de abajo.";
    process: "Process name", "Nombre del proceso";
    window_class: "Window class / app id", "Clase de ventana / app id";
    title_contains: "Title contains", "El título contiene";
    create: "Create", "Crear";
    cancel: "Cancel", "Cancelar";
    add_match: "Add another match", "Añadir otra condición";
    remove: "Remove", "Quitar";
    add_layer: "Add layer", "Añadir capa";
    remove_layer: "Remove layer", "Quitar capa";
    button_column: "Button", "Botón";
    action_column: "Action", "Acción";
    identify: "Identify button", "Identificar botón";
    identifying: "Press a button on your mouse…", "Pulsa un botón del ratón…";
    identify_timeout: "No button was pressed.", "No se pulsó ningún botón.";
    identified: "You pressed:", "Pulsaste:";
    apply: "Apply", "Aplicar";
    revert: "Revert", "Revertir";
    applying: "Applying…", "Aplicando…";
    applied: "Saved.", "Guardado.";
    unsaved: "Unsaved changes", "Cambios sin guardar";
    connected: "Daemon connected", "Daemon conectado";
    not_running: "Daemon not running: editing the config file", "Daemon detenido: se edita el archivo de configuración";
    demo_mode: "Demo mode", "Modo demo";
    start_daemon: "Start daemon", "Iniciar daemon";
    pause: "Pause", "Pausar";
    active: "Active", "Activo";
    no_active_app: "no focused app", "sin app enfocada";
    loading: "Loading…", "Cargando…";
    load_failed: "Could not load the configuration. Apply is disabled so the file is not overwritten:",
        "No se pudo cargar la configuración. Aplicar está desactivado para no sobrescribir el archivo:";
    changed_outside: "The configuration changed outside this window. Apply will overwrite it; Revert loads it.",
        "La configuración cambió fuera de esta ventana. Aplicar la sobrescribe; Revertir la carga.";
    record: "Record", "Grabar";
    recording: "Press the keys… (Esc cancels)", "Pulsa las teclas… (Esc cancela)";
    add_key: "Add key…", "Añadir tecla…";
    clear: "Clear", "Borrar";
    no_keys: "No keys", "Sin teclas";
    speed: "Speed", "Velocidad";
    max_speed: "Top speed", "Velocidad máxima";
    acceleration: "Acceleration", "Aceleración";
    inertia: "Inertia", "Inercia";
    rate: "Rate", "Frecuencia";
    steps: "Notches", "Muescas";
    repeat: "Repeat every", "Repetir cada";
    unit_speed: "notches/s", "muescas/s";
    unit_accel: "notches/s²", "muescas/s²";
    program: "Program and arguments", "Programa y argumentos";
    program_hint: "e.g. konsole --new-tab (quote arguments with spaces)", "p. ej. konsole --new-tab (usa comillas si hay espacios)";
    add_step: "Add step", "Añadir paso";
    move_up: "Up", "Subir";
    delay_ms: "Delay (ms)", "Espera (ms)";
    not_responding: "Daemon not responding", "El daemon no responde";
    pausing: "Pausing…", "Pausando…";
    resuming: "Resuming…", "Reanudando…";
    record_hint: "Keys are sent as US-layout positions. For symbols of other layouts use Add key.",
        "Las teclas se envían como posiciones del teclado US. Para símbolos de otras distribuciones usa Añadir tecla.";
    unrecordable: "This key can't be recorded here, use Add key.",
        "Esta tecla no se puede grabar aquí, usa Añadir tecla.";
    invalid_number: "Not a valid number; the last valid value is kept.",
        "No es un número válido; se conserva el último valor válido.";
    inherited_shift: "App profiles inherit Default's layers by number, so removing this one changes what they get.",
        "Los perfiles de app heredan las capas de Default por número, así que quitar esta cambia lo que reciben.";
    confirm_remove: "Remove anyway", "Quitar de todos modos";
    config_error: "The config file is invalid, so the daemon is running on the default settings. Applying would overwrite your file.",
        "El archivo de configuración no es válido, así que el daemon usa los ajustes por defecto. Aplicar sobrescribiría tu archivo.";
    confirm_overwrite: "Replace the invalid file? A copy is saved next to it first.",
        "¿Reemplazar el archivo no válido? Antes se guarda una copia junto a él.";
    overwrite: "Back up and overwrite", "Copiar y sobrescribir";
    confirm_changed: "The config file was changed outside this window. Replace it? A copy is saved next to it first.",
        "El archivo de configuración se cambió fuera de esta ventana. ¿Reemplazarlo? Antes se guarda una copia junto a él.";
    keep_change: "Keep the change", "Mantener el cambio";
    undo: "Undo", "Deshacer";
    needs_match: "Fill in the process name, window class or title.",
        "Completa el nombre del proceso, la clase de ventana o el título.";
    starting: "Starting…", "Iniciando…";
    warnings: "Daemon warnings", "Avisos del daemon";
    start_at_login: "Start at login", "Iniciar con la sesión";
    start_failed: "Could not start the daemon:", "No se pudo iniciar el daemon:";
    autostart_failed: "Could not change start at login:", "No se pudo cambiar el inicio con la sesión:";
    notches: "Notches", "Muescas";
}

impl Lang {
    pub fn button(self, button: Button) -> &'static str {
        use Button::*;
        match (button, self) {
            (Left, Lang::En) => "Left",
            (Left, Lang::Es) => "Izquierdo",
            (Right, Lang::En) => "Right",
            (Right, Lang::Es) => "Derecho",
            (Middle, Lang::En) => "Middle",
            (Middle, Lang::Es) => "Central",
            (Back, Lang::En) => "Back (side)",
            (Back, Lang::Es) => "Atrás (lateral)",
            (Forward, Lang::En) => "Forward (side)",
            (Forward, Lang::Es) => "Adelante (lateral)",
            (Extra1, _) => "Extra 1",
            (Extra2, _) => "Extra 2",
            (Extra3, _) => "Extra 3",
            (Extra4, _) => "Extra 4",
            (Extra5, _) => "Extra 5",
            (Extra6, _) => "Extra 6",
            (Extra7, _) => "Extra 7",
            (Extra8, _) => "Extra 8",
            (Extra9, _) => "Extra 9",
            (Extra10, _) => "Extra 10",
            (Extra11, _) => "Extra 11",
            // The config name; the GUI work on key triggers replaces this.
            (Key(_), _) => button.name(),
            (WheelUp, Lang::En) => "Wheel up",
            (WheelUp, Lang::Es) => "Rueda arriba",
            (WheelDown, Lang::En) => "Wheel down",
            (WheelDown, Lang::Es) => "Rueda abajo",
            (WheelLeft, Lang::En) => "Wheel left",
            (WheelLeft, Lang::Es) => "Rueda izquierda",
            (WheelRight, Lang::En) => "Wheel right",
            (WheelRight, Lang::Es) => "Rueda derecha",
        }
    }

    pub fn action(self, kind: ActionKind) -> &'static str {
        use ActionKind::*;
        match (kind, self) {
            (Unset, Lang::En) => "Not set",
            (Unset, Lang::Es) => "Sin definir",
            (PassThrough, Lang::En) => "Original function",
            (PassThrough, Lang::Es) => "Función original",
            (Disabled, Lang::En) => "Disabled",
            (Disabled, Lang::Es) => "Desactivado",
            (Button, Lang::En) => "Mouse button",
            (Button, Lang::Es) => "Botón del ratón",
            (DoubleClick, Lang::En) => "Double click",
            (DoubleClick, Lang::Es) => "Doble clic",
            (Keys, Lang::En) => "Keyboard keys",
            (Keys, Lang::Es) => "Teclas",
            (Scroll, Lang::En) => "Scroll",
            (Scroll, Lang::Es) => "Desplazar",
            (LayerHold, Lang::En) => "Layer while held",
            (LayerHold, Lang::Es) => "Capa mientras se mantiene",
            (LayerToggle, Lang::En) => "Toggle layer",
            (LayerToggle, Lang::Es) => "Alternar capa",
            (LayerNext, Lang::En) => "Next layer",
            (LayerNext, Lang::Es) => "Capa siguiente",
            (Run, Lang::En) => "Run program",
            (Run, Lang::Es) => "Ejecutar programa",
            (Sequence, Lang::En) => "Sequence",
            (Sequence, Lang::Es) => "Secuencia",
        }
    }

    pub fn step_kind(self, kind: StepKind) -> &'static str {
        match (kind, self) {
            (StepKind::Keys, Lang::En) => "Tap keys",
            (StepKind::Keys, Lang::Es) => "Pulsar teclas",
            (StepKind::KeyDown, Lang::En) => "Key down",
            (StepKind::KeyDown, Lang::Es) => "Mantener tecla",
            (StepKind::KeyUp, Lang::En) => "Key up",
            (StepKind::KeyUp, Lang::Es) => "Soltar tecla",
            (StepKind::Click, Lang::En) => "Click",
            (StepKind::Click, Lang::Es) => "Clic",
            (StepKind::Delay, Lang::En) => "Delay",
            (StepKind::Delay, Lang::Es) => "Esperar",
            (StepKind::ButtonDown, Lang::En) => "Button down",
            (StepKind::ButtonDown, Lang::Es) => "Mantener botón",
            (StepKind::ButtonUp, Lang::En) => "Button up",
            (StepKind::ButtonUp, Lang::Es) => "Soltar botón",
            (StepKind::Wheel, Lang::En) => "Wheel",
            (StepKind::Wheel, Lang::Es) => "Rueda",
        }
    }

    pub fn direction(self, direction: ScrollDirection) -> &'static str {
        match (direction, self) {
            (ScrollDirection::Up, Lang::En) => "Up",
            (ScrollDirection::Up, Lang::Es) => "Arriba",
            (ScrollDirection::Down, Lang::En) => "Down",
            (ScrollDirection::Down, Lang::Es) => "Abajo",
            (ScrollDirection::Left, Lang::En) => "Left",
            (ScrollDirection::Left, Lang::Es) => "Izquierda",
            (ScrollDirection::Right, Lang::En) => "Right",
            (ScrollDirection::Right, Lang::Es) => "Derecha",
        }
    }

    pub fn scroll_mode(self, mode: ScrollMode) -> &'static str {
        match (mode, self) {
            (ScrollMode::Smooth, Lang::En) => "Smooth",
            (ScrollMode::Smooth, Lang::Es) => "Suave",
            (ScrollMode::Steps, Lang::En) => "Steps",
            (ScrollMode::Steps, Lang::Es) => "Por pasos",
        }
    }

    pub fn key_mode(self, mode: KeyMode) -> &'static str {
        match (mode, self) {
            (KeyMode::Tap, Lang::En) => "Tap once",
            (KeyMode::Tap, Lang::Es) => "Una pulsación",
            (KeyMode::Hold, Lang::En) => "Hold with button",
            (KeyMode::Hold, Lang::Es) => "Mantener con el botón",
        }
    }

    /// Key cap label.
    pub fn key(self, key: Key) -> String {
        let es = self == Lang::Es;
        let name = match key {
            Key::Ctrl => "Ctrl",
            Key::Shift => "Shift",
            Key::Alt => "Alt",
            Key::Super => "Super",
            Key::Escape => "Esc",
            Key::Space => {
                if es {
                    "Espacio"
                } else {
                    "Space"
                }
            }
            Key::Enter => "Enter",
            Key::Delete => {
                if es {
                    "Supr"
                } else {
                    "Delete"
                }
            }
            Key::Up => "↑",
            Key::Down => "↓",
            Key::Left => "←",
            Key::Right => "→",
            Key::Minus => "-",
            Key::Equal => "=",
            Key::LeftBracket => "[",
            Key::RightBracket => "]",
            Key::Backslash => "\\",
            Key::Semicolon => ";",
            Key::Apostrophe => "'",
            Key::Grave => "`",
            Key::Comma => ",",
            Key::Period => ".",
            Key::Slash => "/",
            _ => {
                let debug = format!("{key:?}");
                return debug
                    .strip_prefix("Digit")
                    .map_or(debug.clone(), Into::into);
            }
        };
        name.into()
    }

    pub fn layer_number(self, n: usize, name: &str) -> String {
        let default = match self {
            Lang::En => format!("Layer {n}"),
            Lang::Es => format!("Capa {n}"),
        };
        if name.is_empty() || name == format!("Layer {n}") {
            default
        } else {
            format!("{n}. {name}")
        }
    }

    pub fn backend_error(self, error: &BackendError) -> String {
        let es = self == Lang::Es;
        match error {
            BackendError::NotRunning if es => "mousecraftd no se está ejecutando".into(),
            BackendError::NotRunning => "mousecraftd is not running".into(),
            BackendError::Unexpected(response) if es => {
                format!("respuesta inesperada de mousecraftd: {response}")
            }
            BackendError::Unexpected(response) => {
                format!("unexpected response from mousecraftd: {response}")
            }
            BackendError::NotResponding if es => "mousecraftd no responde".into(),
            BackendError::NotResponding => "mousecraftd is not responding".into(),
            BackendError::Panicked(e) if es => format!("Error interno: {e}"),
            BackendError::Panicked(e) => format!("Internal error: {e}"),
            BackendError::Message(message) => message.clone(),
            BackendError::NoBackup(path) if es => format!(
                "No se guardó: no se pudo hacer una copia porque {} no existe. Puede que el daemon use otro archivo.",
                path.display()
            ),
            BackendError::NoBackup(path) => format!(
                "Not saved: no copy could be made because {} does not exist. The daemon may be using another file.",
                path.display()
            ),
        }
    }

    /// Why starting the daemon did not leave one running.
    pub fn start_error(self, error: &StartError) -> String {
        let es = self == Lang::Es;
        let detail = match error {
            StartError::Exited { status, line } if line.is_empty() => status.clone(),
            StartError::Exited { status, line } => format!("{status}: {line}"),
            StartError::NotAnswering if es => "sigue sin responder".into(),
            StartError::NotAnswering => "it is not answering yet".into(),
            StartError::Unit(text) | StartError::Other(text) => text.clone(),
        };
        format!("{} {detail}", self.start_failed())
    }

    pub fn left_warning(self, layer: usize) -> String {
        let layer = self.layer_number(layer, "");
        match self {
            Lang::En => format!(
                "The Left button in Default, {layer}, will no longer left-click. You may not be able to undo this with the mouse."
            ),
            Lang::Es => format!(
                "El botón izquierdo en Default, {layer}, dejará de hacer clic izquierdo. Puede que no puedas deshacerlo con el ratón."
            ),
        }
    }

    pub fn shadowed_by(self, winner: &str) -> String {
        match self {
            Lang::En => format!(
                "Never applies: “{winner}”, above, already matches the same apps and the first match wins."
            ),
            Lang::Es => format!(
                "Nunca se aplica: “{winner}”, más arriba, ya coincide con las mismas apps y gana la primera."
            ),
        }
    }

    /// Notice after removing a layer that others pointed at.
    pub fn now_disabled(self, bindings: &[(usize, Button)]) -> String {
        let list: Vec<String> = bindings
            .iter()
            .map(|&(layer, button)| {
                format!("{} · {}", self.layer_number(layer, ""), self.button(button))
            })
            .collect();
        let list = list.join(", ");
        match self {
            Lang::En => format!("Now disabled, they pointed at the removed layer: {list}"),
            Lang::Es => format!("Ahora desactivados, apuntaban a la capa quitada: {list}"),
        }
    }

    pub fn copy_name(self, name: &str) -> String {
        match self {
            Lang::En => format!("{name} copy"),
            Lang::Es => format!("Copia de {name}"),
        }
    }

    /// A validation error, saying where it is.
    pub fn invalid(self, invalid: &Invalid, profile: Option<&str>) -> String {
        let mut at: Vec<String> = profile.map(str::to_string).into_iter().collect();
        if let Place::Binding { layer, button } = invalid.place {
            at.push(self.layer_number(layer + 1, ""));
            at.push(self.button(button).into());
        }
        if at.is_empty() {
            invalid.message.clone()
        } else {
            format!("{}: {}", at.join(" · "), invalid.message)
        }
    }

    pub fn saved_with_backup(self, path: &std::path::Path) -> String {
        match self {
            Lang::En => format!("Saved. The old file was copied to {}", path.display()),
            Lang::Es => format!(
                "Guardado. El archivo anterior se copió a {}",
                path.display()
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lang(vars: &[(&str, &str)]) -> Lang {
        with_system(vars, None)
    }

    fn with_system(vars: &[(&str, &str)], system: Option<&str>) -> Lang {
        Lang::from_vars(
            |name| {
                vars.iter()
                    .find(|(k, _)| *k == name)
                    .map(|(_, v)| v.to_string())
            },
            || system.map(str::to_string),
        )
    }

    #[test]
    fn language_from_environment() {
        assert_eq!(lang(&[]), Lang::En);
        assert_eq!(lang(&[("LANG", "es_CL.UTF-8")]), Lang::Es);
        assert_eq!(lang(&[("LANG", "es_CL.UTF-8"), ("LC_ALL", "C")]), Lang::En);
        assert_eq!(lang(&[("LANG", "en_US.UTF-8"), ("LC_ALL", "")]), Lang::En);
    }

    #[test]
    fn system_locale_is_the_last_resort() {
        assert_eq!(with_system(&[], Some("es-CL")), Lang::Es);
        assert_eq!(with_system(&[("LANG", "en_US")], Some("es-CL")), Lang::En);
    }

    #[test]
    fn digit_keys_drop_the_prefix() {
        assert_eq!(Lang::En.key(Key::Digit7), "7");
        assert_eq!(Lang::En.key(Key::F5), "F5");
    }
}
