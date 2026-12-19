//! Every user-facing string, in English and Spanish.
//!
//! Unless the user picks one (see `language.rs`), the language comes from
//! `LC_ALL`, then `LC_MESSAGES`, then `LANG`, then, on Windows, the user's
//! locale; anything that does not start with `es` is English.

use mousecraft_core::config::{KeyMode, ScrollDirection, ScrollMode};
use mousecraft_core::{Button, Key};

use crate::backend::BackendError;
use crate::model::presets::Preset;
use crate::model::{ActionKind, Invalid, Place, RunMode, StepKind};
use crate::service::StartError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    En,
    Es,
}

impl Lang {
    pub const ALL: [Lang; 2] = [Lang::En, Lang::Es];

    /// The language's name in itself, so it can be found from any other one.
    pub fn own_name(self) -> &'static str {
        match self {
            Lang::En => "English",
            Lang::Es => "Español",
        }
    }

    /// The ISO 639-1 code.
    pub fn code(self) -> &'static str {
        match self {
            Lang::En => "en",
            Lang::Es => "es",
        }
    }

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
    language: "Language", "Idioma";
    system_language: "Same as the system", "El del sistema";
    language_not_saved: "The language could not be saved, so it lasts until this window closes:",
        "No se pudo guardar el idioma, así que dura hasta cerrar esta ventana:";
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
    identifying: "The next press or scroll is captured, whatever it is.",
        "Se captura la siguiente pulsación o desplazamiento, sea cual sea.";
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
    chord_full: "A chord can have at most 16 keys.",
        "Una combinación puede tener como máximo 16 teclas.";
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
    add_button: "Add button…", "Añadir botón…";
    add_button_title: "Add a button", "Añadir un botón";
    press_on_mouse: "Press the button on your mouse", "Pulsa el botón en tu ratón";
    keyboard_note: "Some gaming mice send keyboard keys for their side buttons; they are listed as keys.",
        "Algunos ratones gaming envían teclas de teclado con sus botones laterales; aparecen como teclas.";
    search_buttons: "Search buttons and keys", "Buscar botones y teclas";
    no_matches: "Nothing matches.", "No hay coincidencias.";
    close: "Close", "Cerrar";
    shortcuts: "Common shortcuts", "Atajos comunes";
    edit_macro: "Edit macro", "Editar macro";
    close_editor: "Close editor", "Cerrar editor";
    record_macro: "Record", "Grabar";
    record_title: "Record a macro", "Grabar una macro";
    record_timing: "Record timing", "Grabar las pausas";
    record_click_here: "Type on the keyboard. Click in this box to record mouse clicks.",
        "Escribe en el teclado. Haz clic en este recuadro para grabar clics del ratón.";
    record_limits: "Stops after 60 s. Add by hand any shortcut the desktop takes (Alt, Super), and AltGr, Caps Lock or Num Lock, which cannot be recorded. Buttons that already have an action still run it while recording.",
        "Se detiene a los 60 s. Añade a mano los atajos que toma el escritorio (Alt, Super) y AltGr, Bloq Mayús o Bloq Num, que no se pueden grabar. Los botones que ya tienen una acción la siguen ejecutando mientras grabas.";
    stop_recording: "Stop", "Detener";
    nothing_recorded: "Nothing was recorded.", "No se grabó nada.";
    record_again: "Record again", "Grabar de nuevo";
    replace_steps: "Replace", "Reemplazar";
    append_steps: "Append", "Añadir al final";
    discard: "Discard", "Descartar";
    recording_truncated: "The recording was longer than a macro can be and was cut.",
        "La grabación era más larga de lo que admite una macro y se recortó.";
    playback: "Playback", "Reproducción";
    times: "Times", "Veces";
    pause_between: "Pause between runs (ms)", "Pausa entre repeticiones (ms)";
    no_steps: "No steps yet. Record them or add them one by one.",
        "Aún no hay pasos. Grábalos o añádelos uno a uno.";
    move_down: "Down", "Bajar";
    insert_below: "Insert below", "Insertar debajo";
    empty_macro: "The macro has no steps.", "La macro no tiene pasos.";
    empty_chord: "The chord has no keys.", "La combinación no tiene teclas.";
    duplicate_key: "A key appears twice in the chord.",
        "Una tecla aparece dos veces en la combinación.";
    bad_step_button: "A step can only press a mouse button, not a wheel direction or key trigger.",
        "Un paso solo puede pulsar un botón del ratón, no una rueda ni una tecla.";
    total_delay: "The macro's delays add up to more than 60000 ms.",
        "Las esperas de la macro suman más de 60000 ms.";
    too_many_steps: "A macro can have at most 512 steps.",
        "Una macro puede tener como máximo 512 pasos.";
    times_range: "The number of times must be between 1 and 1000.",
        "El número de veces debe estar entre 1 y 1000.";
    gap_range: "The pause between runs cannot be more than 60000 ms.",
        "La pausa entre repeticiones no puede superar los 60000 ms.";
    wheel_range: "Wheel notches must be between 1 and 100.",
        "Las muescas de la rueda deben estar entre 1 y 100.";
    run_empty: "Program and arguments cannot be empty.",
        "El programa y los argumentos no pueden estar vacíos.";
}

impl Lang {
    pub fn button(self, button: Button) -> String {
        use Button::*;
        // Mouse buttons are numbered from 1; the first five have names.
        let extra = |n: usize| format!("Extra {n} ({} {})", self.button_word(), n + 5);
        let name = match (button, self) {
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
            (Extra1, _) => return extra(1),
            (Extra2, _) => return extra(2),
            (Extra3, _) => return extra(3),
            (Extra4, _) => return extra(4),
            (Extra5, _) => return extra(5),
            (Extra6, _) => return extra(6),
            (Extra7, _) => return extra(7),
            (Extra8, _) => return extra(8),
            (Extra9, _) => return extra(9),
            (Extra10, _) => return extra(10),
            (Extra11, _) => return extra(11),
            (Key(key), Lang::En) => return format!("{} key (from the mouse)", self.key(key)),
            (Key(key), Lang::Es) => return format!("Tecla {} (desde el ratón)", self.key(key)),
            (WheelUp, Lang::En) => "Wheel up",
            (WheelUp, Lang::Es) => "Rueda arriba",
            (WheelDown, Lang::En) => "Wheel down",
            (WheelDown, Lang::Es) => "Rueda abajo",
            (WheelLeft, Lang::En) => "Wheel left",
            (WheelLeft, Lang::Es) => "Rueda izquierda",
            (WheelRight, Lang::En) => "Wheel right",
            (WheelRight, Lang::Es) => "Rueda derecha",
        };
        name.into()
    }

    fn button_word(self) -> &'static str {
        match self {
            Lang::En => "button",
            Lang::Es => "botón",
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
            (Sequence, _) => "Macro",
        }
    }

    pub fn preset(self, preset: Preset) -> &'static str {
        let (en, es) = match preset {
            Preset::Copy => ("Copy", "Copiar"),
            Preset::Paste => ("Paste", "Pegar"),
            Preset::Cut => ("Cut", "Cortar"),
            Preset::Undo => ("Undo", "Deshacer"),
            Preset::Redo => ("Redo", "Rehacer"),
            Preset::NewTab => ("New tab", "Pestaña nueva"),
            Preset::CloseTab => ("Close tab", "Cerrar pestaña"),
            Preset::ReopenTab => ("Reopen closed tab", "Reabrir pestaña cerrada"),
            Preset::NextTab => ("Next tab", "Pestaña siguiente"),
            Preset::PreviousTab => ("Previous tab", "Pestaña anterior"),
            Preset::BrowserBack => ("Browser back", "Atrás en el navegador"),
            Preset::BrowserForward => ("Browser forward", "Adelante en el navegador"),
            Preset::Refresh => ("Refresh (F5)", "Recargar (F5)"),
            Preset::Screenshot => ("Screenshot", "Captura de pantalla"),
            Preset::PlayPause => ("Play / pause", "Reproducir / pausar"),
            Preset::NextTrack => ("Next track", "Pista siguiente"),
            Preset::PreviousTrack => ("Previous track", "Pista anterior"),
            Preset::VolumeUp => ("Volume up", "Subir volumen"),
            Preset::VolumeDown => ("Volume down", "Bajar volumen"),
            Preset::Mute => ("Mute", "Silenciar"),
            Preset::Autoclicker => ("Autoclicker (on/off)", "Autoclic (activar/desactivar)"),
        };
        match self {
            Lang::En => en,
            Lang::Es => es,
        }
    }

    pub fn run_mode(self, mode: RunMode) -> &'static str {
        match (mode, self) {
            (RunMode::Once, Lang::En) => "Once",
            (RunMode::Once, Lang::Es) => "Una vez",
            (RunMode::Times, Lang::En) => "N times",
            (RunMode::Times, Lang::Es) => "N veces",
            (RunMode::WhileHeld, Lang::En) => "While held",
            (RunMode::WhileHeld, Lang::Es) => "Mientras se mantiene",
            (RunMode::Toggle, Lang::En) => "Toggle on/off",
            (RunMode::Toggle, Lang::Es) => "Activar/desactivar",
        }
    }

    /// The one-line description of a macro, such as "12 steps, while held".
    pub fn macro_summary(self, steps: usize, mode: RunMode, times: u32) -> String {
        let count = match (self, steps) {
            (Lang::En, 1) => "1 step".into(),
            (Lang::En, n) => format!("{n} steps"),
            (Lang::Es, 1) => "1 paso".into(),
            (Lang::Es, n) => format!("{n} pasos"),
        };
        let how = match (mode, self) {
            (RunMode::Times, Lang::En) => format!("{times} times"),
            (RunMode::Times, Lang::Es) => format!("{times} veces"),
            _ => self.run_mode(mode).to_lowercase(),
        };
        format!("{count}, {how}")
    }

    pub fn recorded_so_far(self, events: usize) -> String {
        match self {
            Lang::En => format!("Recording… {events} presses and releases"),
            Lang::Es => format!("Grabando… {events} pulsaciones y sueltas"),
        }
    }

    pub fn not_recorded(self, keys: &[String]) -> String {
        let keys = keys.join(", ");
        match self {
            Lang::En => format!("Not recorded, this app cannot send these keys: {keys}"),
            Lang::Es => format!("Sin grabar, esta app no puede enviar estas teclas: {keys}"),
        }
    }

    /// Why Append is disabled, and how many recorded steps still fit.
    pub fn append_overflow(self, room: usize) -> String {
        match (self, room) {
            (Lang::En, 1) => "Only 1 more step fits in a macro; Append is disabled.".into(),
            (Lang::En, n) => format!("Only {n} more steps fit in a macro; Append is disabled."),
            (Lang::Es, 1) => {
                "Solo cabe 1 paso más en una macro; Añadir al final está desactivado.".into()
            }
            (Lang::Es, n) => {
                format!("Solo caben {n} pasos más en una macro; Añadir al final está desactivado.")
            }
        }
    }

    pub fn step_number(self, n: usize) -> String {
        match self {
            Lang::En => format!("Step {n}"),
            Lang::Es => format!("Paso {n}"),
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

    pub fn invalid_message(self, invalid: &Invalid) -> String {
        if invalid.empty_macro {
            return self.empty_macro().into();
        }
        let message = invalid.message.as_str();
        let text = match message {
            "Keys must not be empty" | "Sequence::Keys must not be empty" => self.empty_chord(),
            "Keys must have at most 16 keys" | "Sequence::Keys must have at most 16 keys" => {
                self.chord_full()
            }
            m if m.starts_with("Keys must not contain duplicate key")
                || m.starts_with("Sequence::Keys must not contain duplicate key") =>
            {
                self.duplicate_key()
            }
            "Sequence button steps must name mouse buttons, not wheel directions or key triggers" => {
                self.bad_step_button()
            }
            "sequence total delay must not exceed 60000 ms" => self.total_delay(),
            "a Sequence may have at most 512 steps" => self.too_many_steps(),
            "sequence times must be in 1..=1000" => self.times_range(),
            "sequence gap_ms must be <= 60000" => self.gap_range(),
            "Sequence::Wheel notches must be in 1..=100" => self.wheel_range(),
            "Run.argv must not be empty and argv[0] must not be empty" => self.run_empty(),
            _ => return invalid.message.clone(),
        };
        text.into()
    }

    /// A footer message for an invalid number in a binding or macro step.
    pub fn invalid_number_at(self, button: Button, step: Option<usize>) -> String {
        let mut at = vec![self.button(button)];
        if let Some(step) = step {
            at.push(self.step_number(step + 1));
        }
        format!("{}: {}", at.join(" · "), self.invalid_number())
    }

    /// A validation error, saying where it is.
    pub fn invalid(self, invalid: &Invalid, profile: Option<&str>) -> String {
        let mut at: Vec<String> = profile.map(str::to_string).into_iter().collect();
        if let Place::Binding {
            layer,
            button,
            step,
        } = invalid.place
        {
            at.push(self.layer_number(layer + 1, ""));
            at.push(self.button(button));
            at.extend(step.map(|step| self.step_number(step + 1)));
        }
        let message = self.invalid_message(invalid);
        if at.is_empty() {
            message
        } else {
            format!("{}: {message}", at.join(" · "))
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
    fn extra_buttons_and_key_triggers_are_named() {
        assert_eq!(Lang::En.button(Button::Extra1), "Extra 1 (button 6)");
        assert_eq!(Lang::Es.button(Button::Extra11), "Extra 11 (botón 16)");
        assert_eq!(
            Lang::En.button(Button::Key(Key::F13)),
            "F13 key (from the mouse)"
        );
        assert_eq!(
            Lang::En.macro_summary(12, RunMode::WhileHeld, 1),
            "12 steps, while held"
        );
    }

    #[test]
    fn digit_keys_drop_the_prefix() {
        assert_eq!(Lang::En.key(Key::Digit7), "7");
        assert_eq!(Lang::En.key(Key::F5), "F5");
    }

    #[test]
    fn recorder_hint_names_keys_that_cannot_be_recorded() {
        let en = Lang::En.record_limits();
        assert!(en.contains("AltGr"), "{en}");
        assert!(en.contains("Caps Lock"), "{en}");
        assert!(en.contains("Num Lock"), "{en}");
        let es = Lang::Es.record_limits();
        assert!(es.contains("AltGr"), "{es}");
        assert!(es.contains("Bloq Mayús"), "{es}");
        assert!(es.contains("Bloq Num"), "{es}");
    }

    #[test]
    fn recorder_hint_says_bound_buttons_still_run_while_recording() {
        let en = Lang::En.record_limits();
        assert!(en.contains("already have an action"), "{en}");
        assert!(en.contains("still run it"), "{en}");
        let es = Lang::Es.record_limits();
        assert!(es.contains("ya tienen una acción"), "{es}");
        assert!(es.contains("siguen ejecutando"), "{es}");
    }

    #[test]
    fn capture_hint_says_the_next_press_or_scroll_is_captured() {
        assert!(Lang::En.identifying().contains("press or scroll"));
        assert!(
            Lang::Es
                .identifying()
                .contains("pulsación o desplazamiento")
        );
    }

    #[test]
    fn macro_errors_are_written_in_both_languages() {
        let invalid = |message: &str| Invalid {
            profile: Some(0),
            place: Place::Binding {
                layer: 0,
                button: Button::Back,
                step: Some(3),
            },
            message: message.into(),
            empty_macro: false,
        };
        for message in [
            "Keys must not be empty",
            "Sequence::Keys must not be empty",
            "Keys must have at most 16 keys",
            "Sequence::Keys must have at most 16 keys",
            "Keys must not contain duplicate key A",
            "Sequence::Keys must not contain duplicate key F13",
            "sequence total delay must not exceed 60000 ms",
            "a Sequence may have at most 512 steps",
            "sequence times must be in 1..=1000",
            "sequence gap_ms must be <= 60000",
            "Sequence::Wheel notches must be in 1..=100",
            "Sequence button steps must name mouse buttons, not wheel directions or key triggers",
            "Run.argv must not be empty and argv[0] must not be empty",
        ] {
            let invalid = invalid(message);
            let en = Lang::En.invalid_message(&invalid);
            let es = Lang::Es.invalid_message(&invalid);
            assert_ne!(en, message, "English kept the core message");
            assert_ne!(es, message, "Spanish kept the core message");
            assert!(!en.contains("::"), "{en}");
            assert!(!es.contains("::"), "{es}");
            assert!(!es.contains("must "), "{es}");
        }
    }
}
