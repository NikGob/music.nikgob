//! Mesh (devices, network, pairing, replicas) UI and errors.

use super::{Locale, PluralForms, plural_forms};

/// Static strings: mesh (devices, network, pairing, replicas) UI and errors.
pub struct MeshStrings {
    /// «1,2 из 27,6 ГБ»: the word between the two sizes.
    pub size_of: &'static str,
    /// A copied file whose hash did not match.
    pub file_damaged: &'static str,
    /// A device's kind in words: «Компьютер», «Raspberry Pi», «Телефон»…
    pub kind_pc: &'static str,
    pub kind_pi: &'static str,
    pub kind_phone: &'static str,
    pub kind_tv: &'static str,
    pub kind_server: &'static str,
    /// A device's storage profile: «Полная копия»…
    pub profile_full: &'static str,
    pub profile_library: &'static str,
    /// The chip of «Избранное…» in a profile menu.
    pub profile_favorites_ellipsis: &'static str,
    pub profile_sound_only: &'static str,
    pub this_computer: &'static str,
    pub guest: &'static str,
    pub map_title: &'static str,
    pub play_here: &'static str,
    pub remote: &'static str,
    /// A device's passport: this window's music moves to that device.
    pub play_there: &'static str,
    /// The music, or the remote, back on this device.
    pub back_here: &'static str,
    pub stores: &'static str,
    pub playing: &'static str,
    pub paused: &'static str,
    pub version: &'static str,
    pub address: &'static str,
    pub last_seen: &'static str,
    pub connect: &'static str,
    pub install: &'static str,
    pub add_device: &'static str,
    pub add_tab_device: &'static str,
    pub forget: &'static str,
    pub forget_anyway: &'static str,
    pub forget_device: &'static str,
    pub name_label: &'static str,
    pub favorites: &'static str,
    pub liked: &'static str,
    /// The originals a device's line notes.
    pub masters: PluralForms,
    pub close_esc: &'static str,
    /// What keeps a device from being added, and why a pairing failed.
    pub links_off: &'static str,
    pub mesh_not_running: &'static str,
    pub mesh_no_answer: &'static str,
    pub mesh_off: &'static str,
    pub api_off: &'static str,
    pub turn_on: &'static str,
    pub local_only: &'static str,
    pub enable_home_network: &'static str,
    pub enable_lan_api: &'static str,
    pub only_holder_adds: &'static str,
    pub only_holder_pairs: &'static str,
    pub platform_pi: &'static str,
    pub platform_linux: &'static str,
    pub platform_windows: &'static str,
    pub install_pi_hint: &'static str,
    pub install_linux_hint: &'static str,
    pub install_windows_hint: &'static str,
    pub copy_command: &'static str,
    pub download_github: &'static str,
    pub copy_network_link: &'static str,
    pub copy_lan_link: &'static str,
    pub no_lan_addr: &'static str,
    pub wrong_code: &'static str,
    pub invite_gone: &'static str,
    pub invite_cancelled: &'static str,
    pub device_busy: &'static str,
    pub device_paired: &'static str,
    pub ring_full: &'static str,
    pub bad_answer: &'static str,
    pub no_link: &'static str,
    pub pair_save_failed: &'static str,
    pub not_a_ticket: &'static str,
    pub newer_invite: &'static str,
    pub invite_expired: &'static str,
    pub invite_not_made: &'static str,
    pub ring_not_made: &'static str,
    pub no_such_device: &'static str,
    pub code_six_digits: &'static str,
    pub device_gone: &'static str,
    pub already_paired: &'static str,
    /// A forget's failure, said inside another sentence (lowercase).
    pub forget_no_device: &'static str,
    pub forget_only_holder: &'static str,
    pub forget_not_linked: &'static str,
    pub forget_ring_disk: &'static str,
    pub player_silent: &'static str,
    /// The library's sync with a device, on its row.
    pub sync_blocked: &'static str,
    pub sync_refused: &'static str,
    pub sync_clock_ahead: &'static str,
    pub sync_failed: &'static str,
    /// A request to a device, in a toast.
    pub ask_not_in_ring: &'static str,
    pub ask_unreachable: &'static str,
    pub ask_request_failed: &'static str,
    pub ask_no_answer: &'static str,
    pub ask_api_down: &'static str,
    pub ask_player_silent: &'static str,
    pub ask_busy_now: &'static str,
    /// Quick Connect TV pairing UI and errors.
    pub connect_tv: &'static str,
    pub tv_pair_subtitle: &'static str,
    pub tv_pair_code_label: &'static str,
    pub tv_pair_mode_tv: &'static str,
    pub tv_pair_mode_remote: &'static str,
    pub tv_pair_mode_remote_phone: &'static str,
    pub tv_pair_guest_note: &'static str,
    pub tv_pair_connecting: &'static str,
    pub tv_pair_connected: &'static str,
    pub tv_pair_server_this_pc: &'static str,
    pub tv_pair_server_this_phone: &'static str,
    pub tv_pair_mobile_sub: &'static str,
    pub tv_pair_done: &'static str,
    pub tv_pair_other_code: &'static str,
    pub tv_pair_err_code: &'static str,
    pub tv_pair_err_not_found: &'static str,
    pub tv_pair_err_no_lan: &'static str,
    pub tv_pair_err_api_start: &'static str,
    pub tv_pair_err_network: &'static str,
    pub tv_pair_err_bad_host: &'static str,
    pub tv_pair_err_token: &'static str,
    pub tv_pair_err_guest_only: &'static str,
    /// Mesh key rotation, leave network, QR join confirmation, and security UI.
    pub rotate_key: &'static str,
    pub rotate_key_title: &'static str,
    pub rotate_key_body: &'static str,
    pub rotate_key_confirm: &'static str,
    pub leave_network: &'static str,
    pub leave_network_title: &'static str,
    pub leave_network_body: &'static str,
    pub leave_network_confirm: &'static str,
    pub qr_join_title: &'static str,
    pub qr_join_body: &'static str,
    pub qr_join_confirm: &'static str,
    pub qr_join_cancel: &'static str,
    pub qr_join_retrying: &'static str,
    pub qr_join_copy_link: &'static str,
    pub qr_join_have_invite: &'static str,
    pub qr_already_paired_title: &'static str,
    pub qr_already_paired_body: &'static str,
    pub qr_open_add_device: &'static str,
    pub tv_connect_by_code: &'static str,
    pub tv_code_hint: &'static str,
    pub security_section: &'static str,
    pub security_hint: &'static str,
    pub this_device_code: &'static str,
    pub nearby_devices: &'static str,
    pub install_other_devices: &'static str,
    pub mesh_settings_title: &'static str,
    pub mesh_network: &'static str,
    pub device_name: &'static str,
    pub keep_masters: &'static str,
    pub cloud_backup_link: &'static str,
    pub leave_current_network: &'static str,
    pub lan_network_label: &'static str,
    pub this_device_code_hint: &'static str,
    pub nearby_pair_title: &'static str,
    pub qr_scan_hint: &'static str,
    pub qr_guest_hint: &'static str,
    pub qr_guest_badge: &'static str,
    pub qr_create_new_network: &'static str,
    pub qr_create_new_hint: &'static str,
    pub qr_paste_placeholder: &'static str,
    pub qr_join_btn: &'static str,
    pub network_off: &'static str,
    pub network_unpaired: &'static str,
}

pub static RU: MeshStrings = MeshStrings {
    size_of: "из",
    file_damaged: "файл пришёл повреждённым",
    kind_pc: "Компьютер",
    kind_pi: "Raspberry Pi",
    kind_phone: "Телефон",
    kind_tv: "Телевизор",
    kind_server: "Сервер",
    profile_full: "Полная копия",
    profile_library: "Библиотека",
    profile_favorites_ellipsis: "Избранное…",
    profile_sound_only: "Только звук",
    this_computer: "Этот компьютер",
    guest: "Гость",
    map_title: "Карта сети",
    play_here: "Слушать здесь",
    remote: "Пульт",
    play_there: "Играть там",
    back_here: "Вернуть сюда",
    stores: "Хранит",
    playing: "Играет",
    paused: "На паузе",
    version: "Версия",
    address: "Адрес",
    last_seen: "Был в сети",
    connect: "Подключить",
    install: "Установить",
    add_device: "Добавить устройство",
    add_tab_device: "ПК / телефон",
    forget: "Забыть",
    forget_anyway: "Забыть всё равно",
    forget_device: "Забыть устройство",
    name_label: "Название",
    favorites: "Избранное",
    liked: "Любимые",
    masters: PluralForms { one: "оригинал", few: "оригинала", many: "оригиналов" },
    close_esc: "Закрыть (Esc)",
    links_off: "Связь с устройствами выключена",
    mesh_not_running: "Mesh-сеть не запущена",
    mesh_no_answer: "Mesh-сеть не ответила",
    mesh_off: "Mesh-сеть выключена",
    api_off: "API выключен",
    turn_on: "Включить",
    local_only: "Доступ открыт только на этом компьютере",
    enable_home_network: "Включить домашнюю сеть",
    enable_lan_api: "Включить API для сети",
    only_holder_adds: "Добавлять устройства может только главное устройство",
    only_holder_pairs: "Привязывать может только главное устройство",
    platform_pi: "Pi / сервер",
    platform_linux: "Linux",
    platform_windows: "Windows",
    install_pi_hint: "nikgobd — плеер без окна для Raspberry Pi и серверов",
    install_linux_hint: "Полная версия плеера для ПК и ноутбуков с Linux",
    install_windows_hint: "Полная версия плеера для ПК и ноутбуков с Windows",
    copy_command: "Скопировать команду",
    download_github: "Скачать с GitHub",
    copy_network_link: "Скопировать ссылку сети",
    copy_lan_link: "Скопировать LAN-ссылку",
    no_lan_addr: "У компьютера нет адреса в домашней сети",
    wrong_code: "Неверный код",
    invite_gone: "Приглашение истекло или уже использовано",
    invite_cancelled: "Приглашение отменено: слишком много неверных попыток",
    device_busy: "Устройство занято другой привязкой",
    device_paired: "Устройство уже привязано",
    ring_full: "В кольце нет места для нового устройства",
    bad_answer: "Устройство ответило не так",
    no_link: "Нет связи с устройством",
    pair_save_failed: "Не удалось сохранить привязку",
    not_a_ticket: "Это не приглашение",
    newer_invite: "Приглашение от более новой версии",
    invite_expired: "Приглашение истекло",
    invite_not_made: "Не удалось создать приглашение",
    ring_not_made: "Не удалось создать кольцо",
    no_such_device: "Нет такого устройства",
    code_six_digits: "Код — шесть цифр",
    device_gone: "Устройство пропало из сети",
    already_paired: "Это устройство уже привязано",
    forget_no_device: "нет такого устройства",
    forget_only_holder: "забывать устройства может только главное устройство",
    forget_not_linked: "это устройство ни с кем не связано",
    forget_ring_disk: "не удалось записать кольцо на диск",
    player_silent: "Плеер не ответил: он запущен, и Mesh-сеть в нём включена?",
    sync_blocked: "Синхронизация остановлена: метка базы не записана",
    sync_refused: "Устройство не принимает синхронизацию",
    sync_clock_ahead: "Часы устройства спешат",
    sync_failed: "Синхронизация не удалась",
    ask_not_in_ring: "устройство не в кольце",
    ask_unreachable: "устройство недоступно",
    ask_request_failed: "запрос не прошёл",
    ask_no_answer: "устройство не ответило",
    ask_api_down: "API этого устройства не запущен",
    ask_player_silent: "плеер не ответил",
    ask_busy_now: "слишком много дел сразу",
    connect_tv: "Подключить телевизор",
    tv_pair_subtitle: "Введите 6-значный код с экрана телевизора",
    tv_pair_code_label: "Код с экрана ТВ",
    tv_pair_mode_tv: "Звук на ТВ",
    tv_pair_mode_remote: "Пульт для этого ПК",
    tv_pair_mode_remote_phone: "Пульт для телефона",
    tv_pair_guest_note: "ТВ получит гостевой доступ к каталогу без твоих рекомендаций и статистики",
    tv_pair_connecting: "Подключение…",
    tv_pair_connected: "Телевизор подключён!",
    tv_pair_server_this_pc: "Сервер: этот компьютер",
    tv_pair_server_this_phone: "Сервер: этот телефон (локальный API)",
    tv_pair_mobile_sub: "По коду или QR с экрана LG TV",
    tv_pair_done: "Готово",
    tv_pair_other_code: "Другой код",
    tv_pair_err_code: "Введите 6 цифр с экрана телевизора",
    tv_pair_err_not_found: "Код не найден или истёк",
    tv_pair_err_no_lan: "Не удалось определить адрес в домашней сети",
    tv_pair_err_api_start: "Не удалось запустить локальный API для ТВ",
    tv_pair_err_network: "Нет связи с сервером подключения",
    tv_pair_err_bad_host: "Некорректный адрес сервера",
    tv_pair_err_token: "Не удалось создать гостевой токен",
    tv_pair_err_guest_only: "Гостевое устройство не может подключать телевизор",
    rotate_key: "Перевыпустить ключ сети",
    rotate_key_title: "Перевыпустить ключ сети?",
    rotate_key_body: "Остальные устройства потеряют доступ к сети — их придётся подключить заново. Музыка на этом устройстве останется на месте.",
    rotate_key_confirm: "Перевыпустить",
    leave_network: "Выйти из сети",
    leave_network_title: "Выйти из сети?",
    leave_network_body: "Устройство отключится от синхронизации. Скачанная музыка и плейлисты останутся на месте.",
    leave_network_confirm: "Выйти",
    qr_join_title: "Подключиться к сети Mesh?",
    qr_join_body: "Синхронизируются библиотека, плейлисты и управление воспроизведением.",
    qr_join_confirm: "Подключиться",
    qr_join_cancel: "Отмена",
    qr_join_retrying: "Mesh автоматически повторит попытку подключения.",
    qr_join_copy_link: "Скопировать ссылку",
    qr_join_have_invite: "Есть ссылка или код приглашения?",
    qr_already_paired_title: "Уже в сети Mesh",
    qr_already_paired_body: "Чтобы добавить другое устройство в эту сеть, покажите ему свой QR-код.",
    qr_open_add_device: "Добавить устройство",
    tv_connect_by_code: "Подключить телевизор по коду",
    tv_code_hint: "Введите или вставьте 6 цифр с экрана ТВ",
    security_section: "Безопасность сети",
    security_hint: "Ключ сети хранится только на устройствах владельца; гостевые устройства его не получают.",
    this_device_code: "Код этого устройства",
    nearby_devices: "Рядом",
    install_other_devices: "Установить на другое устройство",
    mesh_settings_title: "Параметры Mesh",
    mesh_network: "Mesh-сеть",
    device_name: "Имя этого устройства",
    keep_masters: "Оригиналы FLAC на ПК",
    cloud_backup_link: "Облачный бэкап FLAC",
    leave_current_network: "Выйти из текущей сети",
    lan_network_label: "Локальная сеть",
    this_device_code_hint: "Введите на другом устройстве в «Рядом»",
    nearby_pair_title: "Подключение рядом",
    qr_scan_hint: "Отсканируйте камерой или отправьте ссылку",
    qr_guest_hint: "Только прослушивание, без ключа сети",
    qr_guest_badge: "Гость",
    qr_create_new_network: "Создать новую сеть (QR)",
    qr_create_new_hint: "Сеть создастся, когда подключится второе устройство",
    qr_paste_placeholder: "Ссылка приглашения или код nkm1…",
    qr_join_btn: "Войти",
    network_off: "Выключена",
    network_unpaired: "Не подключено",
};

pub static EN: MeshStrings = MeshStrings {
    size_of: "of",
    file_damaged: "the file arrived damaged",
    kind_pc: "Computer",
    kind_pi: "Raspberry Pi",
    kind_phone: "Phone",
    kind_tv: "TV",
    kind_server: "Server",
    profile_full: "Full copy",
    profile_library: "Library",
    profile_favorites_ellipsis: "Favorites…",
    profile_sound_only: "Sound only",
    this_computer: "This computer",
    guest: "Guest",
    map_title: "Network map",
    play_here: "Play here",
    remote: "Remote",
    play_there: "Play there",
    back_here: "Back here",
    stores: "Stores",
    playing: "Playing",
    paused: "Paused",
    version: "Version",
    address: "Address",
    last_seen: "Last seen",
    connect: "Connect",
    install: "Install",
    add_device: "Add device",
    add_tab_device: "PC / Phone",
    forget: "Forget",
    forget_anyway: "Forget anyway",
    forget_device: "Forget device",
    name_label: "Name",
    favorites: "Favorites",
    liked: "Liked Songs",
    masters: PluralForms { one: "master", few: "masters", many: "masters" },
    close_esc: "Close (Esc)",
    links_off: "Device links are off",
    mesh_not_running: "Mesh is not running",
    mesh_no_answer: "Mesh did not respond",
    mesh_off: "Mesh is off",
    api_off: "The API is off",
    turn_on: "Enable",
    local_only: "Access is limited to this computer",
    enable_home_network: "Enable home network",
    enable_lan_api: "Enable API on LAN",
    only_holder_adds: "Only the main device can add devices",
    only_holder_pairs: "Only the main device can pair",
    platform_pi: "Pi / server",
    platform_linux: "Linux",
    platform_windows: "Windows",
    install_pi_hint: "Headless player for Raspberry Pi and servers (nikgobd)",
    install_linux_hint: "Full desktop player for Linux PCs and laptops",
    install_windows_hint: "Desktop player for Windows PCs and laptops",
    copy_command: "Copy command",
    download_github: "Download from GitHub",
    copy_network_link: "Copy network link",
    copy_lan_link: "Copy LAN link",
    no_lan_addr: "This computer has no address on the home network",
    wrong_code: "Wrong code",
    invite_gone: "The invitation has expired or was already used",
    invite_cancelled: "Invitation cancelled: too many incorrect attempts",
    device_busy: "The device is busy with another pairing",
    device_paired: "The device is already paired",
    ring_full: "No room for another device in the ring",
    bad_answer: "Unexpected response from the device",
    no_link: "Cannot connect to the device",
    pair_save_failed: "Could not save the pairing",
    not_a_ticket: "Not an invitation",
    newer_invite: "Invitation from a newer version",
    invite_expired: "The invitation has expired",
    invite_not_made: "Could not create the invitation",
    ring_not_made: "Could not create the ring",
    no_such_device: "No such device",
    code_six_digits: "The code is six digits",
    device_gone: "The device left the network",
    already_paired: "This device is already paired",
    forget_no_device: "no such device",
    forget_only_holder: "only the main device can forget devices",
    forget_not_linked: "this device is not linked to any others",
    forget_ring_disk: "could not save the ring to disk",
    player_silent: "The player did not respond. Is it running with Mesh enabled?",
    sync_blocked: "Sync stopped: the database sync marker was not saved",
    sync_refused: "The device is not accepting sync",
    sync_clock_ahead: "The device's clock is ahead",
    sync_failed: "Sync failed",
    ask_not_in_ring: "the device is not in the ring",
    ask_unreachable: "the device cannot be reached",
    ask_request_failed: "the request failed",
    ask_no_answer: "the device did not respond",
    ask_api_down: "this device's API is not running",
    ask_player_silent: "the player did not respond",
    ask_busy_now: "the device is busy",
    connect_tv: "Connect TV",
    tv_pair_subtitle: "Enter the 6-digit code shown on your TV",
    tv_pair_code_label: "TV code",
    tv_pair_mode_tv: "Play on TV",
    tv_pair_mode_remote: "Remote for this PC",
    tv_pair_mode_remote_phone: "Remote for this phone",
    tv_pair_guest_note: "The TV gets guest access to your catalog without your recommendations or stats",
    tv_pair_connecting: "Connecting…",
    tv_pair_connected: "TV connected!",
    tv_pair_server_this_pc: "Server: this computer",
    tv_pair_server_this_phone: "Server: this phone (local API)",
    tv_pair_mobile_sub: "By code or QR from LG TV",
    tv_pair_done: "Done",
    tv_pair_other_code: "Another code",
    tv_pair_err_code: "Enter the 6 digits shown on your TV",
    tv_pair_err_not_found: "Code not found or expired",
    tv_pair_err_no_lan: "Could not determine a local address on the home network",
    tv_pair_err_api_start: "Could not start the local API for the TV",
    tv_pair_err_network: "Could not reach the pairing server",
    tv_pair_err_bad_host: "Invalid server address",
    tv_pair_err_token: "Could not create a guest token",
    tv_pair_err_guest_only: "A guest device cannot connect a TV",
    rotate_key: "Rotate network key",
    rotate_key_title: "Rotate network key?",
    rotate_key_body: "Other devices will lose access and need to reconnect. Your music will stay on this device.",
    rotate_key_confirm: "Rotate key",
    leave_network: "Leave network",
    leave_network_title: "Leave network?",
    leave_network_body: "This device will stop syncing. Your downloaded music and playlists will stay here.",
    leave_network_confirm: "Leave",
    qr_join_title: "Join this Mesh network?",
    qr_join_body: "Your library, playlists and playback controls will sync across devices.",
    qr_join_confirm: "Join",
    qr_join_cancel: "Cancel",
    qr_join_retrying: "Mesh will retry automatically.",
    qr_join_copy_link: "Copy link",
    qr_join_have_invite: "Have an invite link or code?",
    qr_already_paired_title: "Already in a Mesh network",
    qr_already_paired_body: "Show your QR code to another device to add it to this network.",
    qr_open_add_device: "Add device",
    tv_connect_by_code: "Connect TV by code",
    tv_code_hint: "Type or paste the 6 digits shown on your TV",
    security_section: "Network security",
    security_hint: "The network key is stored only on owner devices; guest devices never receive it.",
    this_device_code: "This device's code",
    nearby_devices: "Nearby",
    install_other_devices: "Install on another device",
    mesh_settings_title: "Mesh settings",
    mesh_network: "Mesh network",
    device_name: "This device’s name",
    keep_masters: "FLAC originals on this PC",
    cloud_backup_link: "Cloud FLAC backup",
    leave_current_network: "Leave current network",
    lan_network_label: "Local network",
    this_device_code_hint: "Enter on another device under Nearby",
    nearby_pair_title: "Connect nearby",
    qr_scan_hint: "Scan with a camera or share the link",
    qr_guest_hint: "Listen only, without the network key",
    qr_guest_badge: "Guest",
    qr_create_new_network: "Create a new network (QR)",
    qr_create_new_hint: "The network starts when a second device joins",
    qr_paste_placeholder: "Invite link or nkm1… code",
    qr_join_btn: "Join",
    network_off: "Off",
    network_unpaired: "Not connected",
};

locale_table! {
    /// Returns these strings for `loc`.
    mesh_in -> MeshStrings,
    /// Returns these strings for the active process locale.
    mesh,
    { Ru => RU, En => EN }
}

/// The Mesh summary includes the device showing it.
pub fn device_summary_in(loc: Locale, total: usize, online: usize) -> String {
    match loc {
        Locale::Ru => {
            let noun = super::plural(loc, total as u64, "устройство", "устройства", "устройств");
            format!("{total} {noun} · {online} в сети")
        }
        Locale::En => {
            let noun = if total == 1 { "device" } else { "devices" };
            format!("{total} {noun} · {online} online")
        }
    }
}

pub const fn keep_masters_choices_in(loc: Locale) -> [&'static str; 3] {
    match loc {
        Locale::Ru => ["Не удалять", "После 1 копии", "После 2 копий"],
        Locale::En => ["Keep on PC", "After 1 copy", "After 2 copies"],
    }
}

/// The choices of a device's profile menu.
pub const fn profile_choices_in(loc: Locale) -> [&'static str; 4] {
    match loc {
        Locale::Ru => ["Полная копия", "Библиотека", "Избранное…", "Только звук"],
        Locale::En => ["Full copy", "Library", "Favorites…", "Sound only"],
    }
}

/// A device's second line when its disk is nearly full: «Мало места: свободно 1 ГБ».
pub fn fmt_low_space_in(loc: Locale, free: &str) -> String {
    match loc {
        Locale::Ru => format!("Мало места: свободно {free}"),
        Locale::En => format!("Low on space: {free} free"),
    }
}

/// This computer's second line: «296 ГБ · оригиналы 112 ГБ».
pub fn fmt_masters_in(loc: Locale, music: &str, masters: &str) -> String {
    match loc {
        Locale::Ru => format!("{music} · оригиналы {masters}"),
        Locale::En => format!("{music} · masters {masters}"),
    }
}

/// The passport's «свободно 12 ГБ».
pub fn fmt_free_in(loc: Locale, free: &str) -> String {
    match loc {
        Locale::Ru => format!("свободно {free}"),
        Locale::En => format!("{free} free"),
    }
}

/// «Забыть «Pi»?» of the forget's dialog.
pub fn fmt_forget_in(loc: Locale, name: &str) -> String {
    match loc {
        Locale::Ru => format!("Забыть «{name}»?"),
        Locale::En => format!("Forget “{name}”?"),
    }
}

/// What the forget's dialog says about the originals only that device holds.
pub fn fmt_forget_text_in(loc: Locale, originals: Option<u64>) -> String {
    match (loc, originals) {
        (Locale::Ru, Some(n)) => {
            let what = plural_forms(loc, n, &mesh_in(loc).masters);
            format!("Только на этом устройстве лежат проверенные копии: {n} {what} FLAC.")
        }
        (Locale::En, Some(n)) => {
            let what = plural_forms(loc, n, &mesh_in(loc).masters);
            format!("This device holds the only verified copies: {n} FLAC {what}.")
        }
        (Locale::Ru, None) => "Не удалось проверить, есть ли на этом устройстве единственные копии оригиналов FLAC.".to_owned(),
        (Locale::En, None) => "Could not check whether this device holds the only copies of the master FLAC files.".to_owned(),
    }
}

/// «Не удалось открыть сеть: {e}» when the mesh's endpoint cannot be bound.
pub fn fmt_open_net_in(loc: Locale, e: &str) -> String {
    match loc {
        Locale::Ru => format!("Не удалось открыть сеть: {e}"),
        Locale::En => format!("Could not open the network: {e}"),
    }
}

/// The sync's blocker of rows under another id: «Не все изменения приняты: N».
pub fn fmt_sync_conflicts_in(loc: Locale, n: u32) -> String {
    match loc {
        Locale::Ru => format!("Не все изменения приняты: {n}"),
        Locale::En => format!("Not all changes accepted: {n}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_choices_and_sync_words_say_themselves() {
        assert_eq!(profile_choices_in(Locale::Ru), ["Полная копия", "Библиотека", "Избранное…", "Только звук"]);
        assert_eq!(profile_choices_in(Locale::En), ["Full copy", "Library", "Favorites…", "Sound only"]);
        assert_eq!(fmt_sync_conflicts_in(Locale::Ru, 3), "Не все изменения приняты: 3");
        assert_eq!(fmt_sync_conflicts_in(Locale::En, 3), "Not all changes accepted: 3");
        assert_eq!(fmt_open_net_in(Locale::Ru, "x"), "Не удалось открыть сеть: x");
        assert_eq!(fmt_open_net_in(Locale::En, "x"), "Could not open the network: x");
    }

    #[test]
    fn storage_and_questions_say_themselves_in_both_languages() {
        assert_eq!(fmt_low_space_in(Locale::Ru, "1 ГБ"), "Мало места: свободно 1 ГБ");
        assert_eq!(fmt_low_space_in(Locale::En, "1 GB"), "Low on space: 1 GB free");
        assert_eq!(fmt_masters_in(Locale::Ru, "296 ГБ", "112 ГБ"), "296 ГБ · оригиналы 112 ГБ");
        assert_eq!(fmt_masters_in(Locale::En, "296 GB", "112 GB"), "296 GB · masters 112 GB");
        assert_eq!(fmt_free_in(Locale::Ru, "12 ГБ"), "свободно 12 ГБ");
        assert_eq!(fmt_free_in(Locale::En, "12 GB"), "12 GB free");
        assert_eq!(fmt_forget_in(Locale::Ru, "Pi"), "Забыть «Pi»?");
        assert_eq!(fmt_forget_in(Locale::En, "Pi"), "Forget “Pi”?");
    }

    #[test]
    fn the_forget_says_what_would_go_in_both_languages() {
        assert_eq!(
            fmt_forget_text_in(Locale::Ru, Some(12)),
            "Только на этом устройстве лежат проверенные копии: 12 оригиналов FLAC."
        );
        assert_eq!(
            fmt_forget_text_in(Locale::Ru, Some(1)),
            "Только на этом устройстве лежат проверенные копии: 1 оригинал FLAC."
        );
        assert_eq!(
            fmt_forget_text_in(Locale::En, Some(2)),
            "This device holds the only verified copies: 2 FLAC masters."
        );
        assert!(fmt_forget_text_in(Locale::Ru, None).starts_with("Не удалось проверить"));
        assert!(fmt_forget_text_in(Locale::En, None).starts_with("Could not check"));
        assert_eq!(mesh_in(Locale::Ru).playing, "Играет");
        assert_eq!(mesh_in(Locale::Ru).paused, "На паузе");
        assert_eq!(mesh_in(Locale::En).playing, "Playing");
        assert_eq!(mesh_in(Locale::En).paused, "Paused");
        assert_eq!((mesh_in(Locale::Ru).play_there, mesh_in(Locale::Ru).back_here), ("Играть там", "Вернуть сюда"));
        assert_eq!((mesh_in(Locale::En).play_there, mesh_in(Locale::En).back_here), ("Play there", "Back here"));
        assert_eq!(mesh_in(Locale::Ru).rotate_key, "Перевыпустить ключ сети");
        assert_eq!(mesh_in(Locale::En).rotate_key, "Rotate network key");
        assert_eq!(mesh_in(Locale::Ru).leave_network, "Выйти из сети");
        assert_eq!(mesh_in(Locale::En).leave_network, "Leave network");
        assert!(!mesh_in(Locale::Ru).qr_join_title.is_empty());
        assert!(!mesh_in(Locale::En).qr_join_title.is_empty());
        assert!(!mesh_in(Locale::Ru).qr_already_paired_body.is_empty());
        assert!(!mesh_in(Locale::En).qr_already_paired_body.is_empty());
        assert!(!mesh_in(Locale::Ru).tv_connect_by_code.is_empty());
        assert!(!mesh_in(Locale::En).tv_connect_by_code.is_empty());
        assert!(!mesh_in(Locale::Ru).security_hint.is_empty());
        assert!(!mesh_in(Locale::En).security_hint.is_empty());
    }
}
