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
    pub this_device: &'static str,
    pub network_devices: &'static str,
    pub guest_tvs: &'static str,
    pub guest_access: &'static str,
    pub disconnect_tv: &'static str,
    pub favorites_on_device: &'static str,
    pub choose_phone_profile: &'static str,
    pub transfer_paused: &'static str,
    pub synced: &'static str,
    pub not_paired_yet: &'static str,
    pub connected_to_mesh: &'static str,
    pub summary_off: &'static str,
    pub summary_error: &'static str,
    pub summary_starting: &'static str,
    pub no_paired_devices: &'static str,
    pub online: &'static str,
    pub offline: &'static str,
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
    pub peer_update_section: &'static str,
    pub peer_update_available: &'static str,
    pub peer_update_deferred: &'static str,
    pub peer_update_install_now: &'static str,
    pub peer_update_restarting: &'static str,
    pub peer_auto_update: &'static str,
    pub peer_auto_update_note: &'static str,
    pub peer_legacy_update_note: &'static str,
    pub peer_update_offline: &'static str,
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
    pub install_step_download: &'static str,
    pub install_step_connect: &'static str,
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
    pub no_local_address: &'static str,
    pub different_network: &'static str,
    pub join_me_qr_title: &'static str,
    pub join_me_qr_hint: &'static str,
    pub copy_ticket: &'static str,
    pub copy_offline_link: &'static str,
    pub admit_device_title: &'static str,
    pub admit_device_body: &'static str,
    pub admit_as_owner: &'static str,
    pub admit_as_guest: &'static str,
    pub leave_and_join: &'static str,
    pub leave_and_join_body: &'static str,
    pub merge_networks: &'static str,
    pub merge_networks_body: &'static str,
    pub switch_device_only: &'static str,
    pub switch_device_only_body: &'static str,
    pub merge_old_version_warning: &'static str,
    pub merge_owner_required: &'static str,
    pub guest_cannot_add: &'static str,
    pub awaiting_ring_key_title: &'static str,
    pub awaiting_ring_key_offline: &'static str,
    pub sync_ring_key_btn: &'static str,
    pub qr_paste_placeholder: &'static str,
    pub qr_join_btn: &'static str,
    pub connect_by_code_or_link: &'static str,
    pub ring_key_synced_toast: &'static str,
    pub ring_key_sync_requested: &'static str,
    pub ring_key_holder_offline: &'static str,
    pub ring_key_holder_outdated: &'static str,
    pub network_off: &'static str,
    pub network_unpaired: &'static str,
    // Built-in camera QR scanner (Android).
    pub qr_scan_button: &'static str,
    pub qr_scan_aim: &'static str,
    pub qr_scan_not_nikgob: &'static str,
    pub qr_scan_no_permission: &'static str,
    pub qr_scan_allow: &'static str,
    pub qr_scan_open_settings: &'static str,
    pub qr_scan_no_camera: &'static str,
    pub qr_scan_torch_on: &'static str,
    pub qr_scan_torch_off: &'static str,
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
    this_device: "Это устройство",
    network_devices: "Устройства в сети",
    guest_tvs: "Гостевые ТВ",
    guest_access: "Гостевой доступ",
    disconnect_tv: "Отключить телевизор",
    favorites_on_device: "Избранное на устройстве",
    choose_phone_profile: "Выбери профиль для телефона",
    transfer_paused: "Пауза",
    synced: "Синхронизировано",
    not_paired_yet: "Не связано с другими устройствами",
    connected_to_mesh: "Подключено к Mesh",
    summary_off: "Mesh выключена",
    summary_error: "Ошибка Mesh",
    summary_starting: "Запуск Mesh",
    no_paired_devices: "Нет связанных устройств",
    online: "В сети",
    offline: "Не в сети",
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
    peer_update_section: "Обновление",
    peer_update_available: "Доступно обновление",
    peer_update_deferred: "Обновится на паузе",
    peer_update_install_now: "Обновить сейчас",
    peer_update_restarting: "Перезапуск…",
    peer_auto_update: "Автообновление",
    peer_auto_update_note: "Обновляется сам, когда музыка на паузе",
    peer_legacy_update_note: "Обнови один раз через install.sh — дальше сможет обновляться в один клик",
    peer_update_offline: "Устройство не в сети",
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
    only_holder_adds: "Чтобы добавлять устройства, нужен ключ сети",
    only_holder_pairs: "Для подключения нужен ключ сети",
    platform_pi: "Pi / сервер",
    platform_linux: "Linux",
    platform_windows: "Windows",
    install_pi_hint: "Установит nikgobd (плеер без окна) и сразу подключит к сети",
    install_linux_hint: "Полная версия плеера для ПК и ноутбуков с Linux",
    install_windows_hint: "Полная версия плеера для ПК и ноутбуков с Windows",
    install_step_download: "1. Скачай и запусти плеер на том устройстве",
    install_step_connect: "2. Открой эту ссылку там, чтобы подключить к сети",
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
    ring_full: "В Mesh-сети нет места для нового устройства",
    bad_answer: "Устройство ответило не так",
    no_link: "Нет связи с устройством",
    pair_save_failed: "Не удалось сохранить привязку",
    not_a_ticket: "Это не приглашение",
    newer_invite: "Приглашение от более новой версии",
    invite_expired: "Приглашение истекло",
    invite_not_made: "Не удалось создать приглашение",
    ring_not_made: "Не удалось создать Mesh-сеть",
    no_such_device: "Нет такого устройства",
    code_six_digits: "Код — шесть цифр",
    device_gone: "Устройство пропало из сети",
    already_paired: "Это устройство уже привязано",
    forget_no_device: "нет такого устройства",
    forget_only_holder: "для удаления устройств нужен ключ сети",
    forget_not_linked: "это устройство ни с кем не связано",
    forget_ring_disk: "не удалось сохранить данные Mesh-сети",
    player_silent: "Плеер не ответил: он запущен, и Mesh-сеть в нём включена?",
    sync_blocked: "Синхронизация остановлена: метка базы не записана",
    sync_refused: "Устройство не принимает синхронизацию",
    sync_clock_ahead: "Часы устройства спешат",
    sync_failed: "Синхронизация не удалась",
    ask_not_in_ring: "устройство не в Mesh-сети",
    ask_unreachable: "устройство недоступно",
    ask_request_failed: "запрос не прошёл",
    ask_no_answer: "устройство не ответило",
    ask_api_down: "API этого устройства не запущен",
    ask_player_silent: "плеер не ответил",
    ask_busy_now: "слишком много дел сразу",
    connect_tv: "Подключить телевизор",
    tv_pair_subtitle: "Введи 6-значный код с экрана телевизора",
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
    tv_pair_err_code: "Введи 6 цифр с экрана телевизора",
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
    qr_join_title: "Подключиться к Mesh-сети?",
    qr_join_body: "Синхронизируются библиотека, плейлисты и управление воспроизведением.",
    qr_join_confirm: "Подключиться",
    qr_join_cancel: "Отмена",
    qr_join_retrying: "Mesh автоматически повторит попытку подключения.",
    qr_join_copy_link: "Скопировать ссылку",
    qr_join_have_invite: "Есть ссылка или код приглашения?",
    qr_already_paired_title: "Уже в Mesh-сети",
    qr_already_paired_body: "Чтобы добавить другое устройство в эту сеть, покажи ему свой QR-код.",
    qr_open_add_device: "Добавить устройство",
    tv_connect_by_code: "Подключить телевизор по коду",
    tv_code_hint: "Введи или вставь 6 цифр с экрана ТВ",
    security_section: "Безопасность сети",
    security_hint: "Ключ сети хранится только на устройствах владельца. Гости его не получают.",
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
    this_device_code_hint: "Введи на другом устройстве в «Рядом»",
    nearby_pair_title: "Подключение рядом",
    qr_scan_hint: "Отсканируй камерой или отправь ссылку",
    qr_guest_hint: "Только прослушивание, без ключа сети",
    qr_guest_badge: "Гость",
    qr_create_new_network: "Создать новую сеть (QR)",
    qr_create_new_hint: "Сеть создастся, когда подключится второе устройство",
    no_local_address: "Нет адреса для подключения. Подключись к локальной сети или Tailscale.",
    different_network: "Устройства в разных сетях. Подключи их к одной локальной сети или к Tailscale.",
    join_me_qr_title: "QR-код этого устройства",
    join_me_qr_hint: "Отсканируй код на устройстве владельца, чтобы добавить это устройство в Mesh-сеть.",
    copy_ticket: "Скопировать код подключения",
    copy_offline_link: "Скопировать прямую ссылку",
    admit_device_title: "Добавить устройство в Mesh-сеть?",
    admit_device_body: "Владелец может менять библиотеку и добавлять устройства. Гость может только слушать музыку.",
    admit_as_owner: "Добавить как владельца",
    admit_as_guest: "Добавить как гостя",
    leave_and_join: "Сменить сеть",
    leave_and_join_body: "Устройство выйдет из текущей Mesh-сети, только если удастся подключиться к новой.",
    merge_networks: "Объединить сети",
    merge_networks_body: "Перенести все устройства текущей сети ({n}) в новую и объединить библиотеки",
    switch_device_only: "Только это устройство",
    switch_device_only_body: "Выйти из текущей сети только этим устройством; остальные останутся в старой",
    merge_old_version_warning: "Устройства ниже 0.2.6 нужно будет обновить или подключить заново",
    merge_owner_required: "Объединить сети может только устройство с ключом сети и приглашение владельца",
    guest_cannot_add: "Гости не могут добавлять устройства.",
    awaiting_ring_key_title: "Ожидание ключа сети",
    awaiting_ring_key_offline: "Открой плеер на устройстве владельца, где хранится ключ сети.",
    sync_ring_key_btn: "Запросить ключ",
    qr_paste_placeholder: "Ссылка или код (nkm1… или nkj1…)",
    qr_join_btn: "Войти",
    connect_by_code_or_link: "Подключить по ссылке или коду",
    ring_key_synced_toast: "Ключ сети получен",
    ring_key_sync_requested: "Запрос ключа сети отправлен",
    ring_key_holder_offline: "Основное устройство не в сети — открой плеер на нём, чтобы получить ключ",
    ring_key_holder_outdated: "Обнови плеер на основном устройстве, чтобы получить ключ сети",
    network_off: "Выключена",
    network_unpaired: "Не подключено",
    qr_scan_button: "Сканировать QR-код",
    qr_scan_aim: "Наведи камеру на QR-код music.nikgob",
    qr_scan_not_nikgob: "Это не QR-код music.nikgob",
    qr_scan_no_permission: "Разреши доступ к камере, чтобы сканировать QR-коды",
    qr_scan_allow: "Разрешить",
    qr_scan_open_settings: "Открыть настройки",
    qr_scan_no_camera: "Камера недоступна",
    qr_scan_torch_on: "Включить фонарик",
    qr_scan_torch_off: "Выключить фонарик",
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
    this_device: "This device",
    network_devices: "Devices in network",
    guest_tvs: "Guest TVs",
    guest_access: "Guest access",
    disconnect_tv: "Disconnect TV",
    favorites_on_device: "Favorites on this device",
    choose_phone_profile: "Choose a phone storage profile",
    transfer_paused: "Paused",
    synced: "Synced",
    not_paired_yet: "Not paired yet",
    connected_to_mesh: "Connected to Mesh",
    summary_off: "Mesh off",
    summary_error: "Mesh error",
    summary_starting: "Starting Mesh",
    no_paired_devices: "No paired devices",
    online: "Online",
    offline: "Offline",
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
    peer_update_section: "Update",
    peer_update_available: "Update available",
    peer_update_deferred: "Updates when paused",
    peer_update_install_now: "Install now",
    peer_update_restarting: "Restarting…",
    peer_auto_update: "Auto-update",
    peer_auto_update_note: "Updates automatically when playback is idle",
    peer_legacy_update_note: "Update once via install.sh to enable one-click remote updates",
    peer_update_offline: "Device is offline",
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
    only_holder_adds: "You need the network key to add devices",
    only_holder_pairs: "Pairing requires the network key",
    platform_pi: "Pi / server",
    platform_linux: "Linux",
    platform_windows: "Windows",
    install_pi_hint: "Installs nikgobd (headless player) and connects it to your network",
    install_linux_hint: "Full desktop player for Linux PCs and laptops",
    install_windows_hint: "Desktop player for Windows PCs and laptops",
    install_step_download: "1. Download and launch the player on that device",
    install_step_connect: "2. Open this link there to join your network",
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
    forget_only_holder: "you need the network key to forget devices",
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
    security_hint: "Only owner devices store the network key. Guests never receive it.",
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
    no_local_address: "No local address available. Connect to a local network or Tailscale.",
    different_network: "The devices are on different networks. Connect both to the same local network or Tailscale.",
    join_me_qr_title: "QR code for this device",
    join_me_qr_hint: "Scan this code on an owner device to add this device to your Mesh network.",
    copy_ticket: "Copy pairing code",
    copy_offline_link: "Copy offline link",
    admit_device_title: "Add this device to your Mesh network?",
    admit_device_body: "Owners can edit the library and add devices. Guests can only listen to music.",
    admit_as_owner: "Add as owner",
    admit_as_guest: "Add as guest",
    leave_and_join: "Switch networks",
    leave_and_join_body: "This device will leave its current Mesh network only if it can join the new one.",
    merge_networks: "Merge networks",
    merge_networks_body: "Move all devices from this network ({n}) into the new one and merge libraries",
    switch_device_only: "This device only",
    switch_device_only_body: "Leave the current network on this device only; other devices stay in the old one",
    merge_old_version_warning: "Devices older than 0.2.6 will need an update or manual reconnect",
    merge_owner_required: "Only a device holding the network key can merge networks, and the invite must be for an owner",
    guest_cannot_add: "Guests can’t add devices.",
    awaiting_ring_key_title: "Waiting for the network key",
    awaiting_ring_key_offline: "Open the player on an owner device that has the network key.",
    sync_ring_key_btn: "Request key",
    qr_paste_placeholder: "Pairing link or code (nkm1… or nkj1…)",
    qr_join_btn: "Join",
    connect_by_code_or_link: "Connect by link or code",
    ring_key_synced_toast: "Network key synced",
    ring_key_sync_requested: "Network key request sent",
    ring_key_holder_offline: "No key holder is online — open the player on an owner device to sync the key",
    ring_key_holder_outdated: "Update the player on your owner device to receive the network key",
    network_off: "Off",
    network_unpaired: "Not connected",
    qr_scan_button: "Scan QR code",
    qr_scan_aim: "Point the camera at a music.nikgob QR code",
    qr_scan_not_nikgob: "This isn’t a music.nikgob QR code",
    qr_scan_no_permission: "Allow camera access to scan QR codes",
    qr_scan_allow: "Allow",
    qr_scan_open_settings: "Open settings",
    qr_scan_no_camera: "Camera unavailable",
    qr_scan_torch_on: "Turn on flashlight",
    qr_scan_torch_off: "Turn off flashlight",
};

locale_table! {
    /// Returns these strings for `loc`.
    mesh_in -> MeshStrings,
    /// Returns these strings for the active process locale.
    mesh,
    { Ru => RU, En => EN }
}

pub fn fmt_peer_downloading_in(loc: Locale, percent: Option<u8>) -> String {
    let verb = match loc {
        Locale::Ru => "Скачиваю",
        Locale::En => "Downloading",
    };
    match percent {
        Some(p) => format!("{verb} {}%", p.min(100)),
        None => format!("{verb}…"),
    }
}

/// Peers can report either a package version or a release tag.
pub fn fmt_version_tag(raw: &str) -> String {
    let version = raw.trim().trim_start_matches('v').trim_start();
    if version.is_empty() { String::new() } else { format!("v{version}") }
}

pub fn fmt_peer_version(current: Option<&str>, target: Option<&str>) -> String {
    let cur = fmt_version_tag(current.unwrap_or_default());
    let tgt = fmt_version_tag(target.unwrap_or_default());
    if tgt.is_empty() {
        cur
    } else if cur.is_empty() || cur == tgt {
        tgt
    } else {
        format!("{cur} → {tgt}")
    }
}

/// The phone's settings subtitle counts only remote devices.
pub fn fmt_peer_summary_in(loc: Locale, total: usize, online: usize, profile: &str) -> String {
    match loc {
        Locale::Ru => format!("В сети {online} из {total} · {profile}"),
        Locale::En => format!("{online} of {total} online · {profile}"),
    }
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

pub fn fmt_admit_device_title_in(loc: Locale, name: &str) -> String {
    let name = name.trim();
    if name.is_empty() {
        return mesh_in(loc).admit_device_title.to_owned();
    }
    match loc {
        Locale::Ru => format!("Добавить «{name}» в Mesh-сеть?"),
        Locale::En => format!("Add “{name}” to your Mesh network?"),
    }
}

pub fn fmt_awaiting_ring_key_from_in(loc: Locale, holder_name: &str) -> String {
    let holder_name = holder_name.trim();
    if holder_name.is_empty() {
        return mesh_in(loc).awaiting_ring_key_title.to_owned();
    }
    match loc {
        Locale::Ru => format!("Ждём ключ сети от устройства «{holder_name}»…"),
        Locale::En => format!("Waiting for the network key from “{holder_name}”…"),
    }
}

pub fn fmt_ring_key_holder_outdated_in(loc: Locale, holder_name: &str) -> String {
    let holder_name = holder_name.trim();
    if holder_name.is_empty() {
        return mesh_in(loc).ring_key_holder_outdated.to_owned();
    }
    match loc {
        Locale::Ru => format!("Обнови плеер на «{holder_name}», чтобы получить ключ сети"),
        Locale::En => format!("Update the player on “{holder_name}” to receive the network key"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phone_device_labels_in_both_languages() {
        assert_eq!(fmt_peer_summary_in(Locale::Ru, 3, 2, RU.profile_library), "В сети 2 из 3 · Библиотека");
        assert_eq!(fmt_peer_summary_in(Locale::En, 3, 2, EN.profile_library), "2 of 3 online · Library");
        for s in [&RU, &EN] {
            for label in [
                s.this_device,
                s.network_devices,
                s.guest_tvs,
                s.guest_access,
                s.disconnect_tv,
                s.favorites_on_device,
                s.choose_phone_profile,
                s.transfer_paused,
                s.synced,
                s.not_paired_yet,
                s.connected_to_mesh,
                s.summary_off,
                s.summary_error,
                s.summary_starting,
                s.no_paired_devices,
                s.online,
                s.offline,
            ] {
                assert!(!label.trim().is_empty());
            }
        }
    }

    #[test]
    fn peer_updates_in_both_languages() {
        for (loc, verb) in [(Locale::Ru, "Скачиваю"), (Locale::En, "Downloading")] {
            let s = mesh_in(loc);
            for label in [
                s.peer_update_section,
                s.peer_update_available,
                s.peer_update_deferred,
                s.peer_update_install_now,
                s.peer_update_restarting,
                s.peer_auto_update,
                s.peer_auto_update_note,
                s.peer_legacy_update_note,
                s.peer_update_offline,
            ] {
                assert!(!label.trim().is_empty());
            }
            assert!(s.peer_legacy_update_note.contains("install.sh"));
            assert_eq!(fmt_peer_downloading_in(loc, None), format!("{verb}…"));
            for (p, expected) in [(0, 0), (42, 42), (100, 100), (255, 100)] {
                assert_eq!(fmt_peer_downloading_in(loc, Some(p)), format!("{verb} {expected}%"));
            }
        }
    }

    #[test]
    fn peer_versions_show_each_distinct_tag_once() {
        for raw in ["0.2.4", "v0.2.4", "  v0.2.4  ", "vv0.2.4"] {
            assert_eq!(fmt_version_tag(raw), "v0.2.4");
        }
        assert_eq!(fmt_version_tag("   "), "");
        assert_eq!(fmt_version_tag("v"), "");
        assert_eq!(fmt_peer_version(None, None), "");
        assert_eq!(fmt_peer_version(Some(" "), Some("")), "");
        assert_eq!(fmt_peer_version(Some("0.2.4"), None), "v0.2.4");
        assert_eq!(fmt_peer_version(None, Some("0.2.9")), "v0.2.9");
        assert_eq!(fmt_peer_version(Some("v0.2.4"), Some(" ")), "v0.2.4");
        assert_eq!(fmt_peer_version(Some(" "), Some("v0.2.9")), "v0.2.9");
        assert_eq!(fmt_peer_version(Some(" 0.2.4"), Some("v0.2.4 ")), "v0.2.4");
        assert_eq!(fmt_peer_version(Some("v0.2.4"), Some("0.2.9")), "v0.2.4 → v0.2.9");
    }

    #[test]
    fn pairing_and_key_prompts_in_both_languages() {
        assert_eq!(mesh_in(Locale::Ru).qr_join_title, "Подключиться к Mesh-сети?");
        assert_eq!(mesh_in(Locale::Ru).qr_already_paired_title, "Уже в Mesh-сети");
        for loc in [Locale::Ru, Locale::En] {
            let s = mesh_in(loc);
            for label in [
                s.no_local_address,
                s.different_network,
                s.join_me_qr_title,
                s.join_me_qr_hint,
                s.copy_ticket,
                s.copy_offline_link,
                s.admit_device_title,
                s.admit_device_body,
                s.admit_as_owner,
                s.admit_as_guest,
                s.leave_and_join,
                s.leave_and_join_body,
                s.guest_cannot_add,
                s.awaiting_ring_key_title,
                s.awaiting_ring_key_offline,
                s.sync_ring_key_btn,
                s.connect_by_code_or_link,
                s.ring_key_synced_toast,
                s.ring_key_sync_requested,
                s.ring_key_holder_offline,
                s.ring_key_holder_outdated,
            ] {
                assert!(!label.trim().is_empty());
            }
            assert!(s.qr_paste_placeholder.contains("nkm1…") && s.qr_paste_placeholder.contains("nkj1…"));
            assert!(fmt_admit_device_title_in(loc, "Кухня").contains("Кухня"));
            assert!(fmt_awaiting_ring_key_from_in(loc, "Laptop").contains("Laptop"));
            assert!(fmt_ring_key_holder_outdated_in(loc, "PC").contains("PC"));
            assert_eq!(fmt_admit_device_title_in(loc, "  "), s.admit_device_title);
            assert_eq!(fmt_awaiting_ring_key_from_in(loc, ""), s.awaiting_ring_key_title);
            assert_eq!(fmt_ring_key_holder_outdated_in(loc, "  "), s.ring_key_holder_outdated);
        }
    }

    #[test]
    fn qr_scanner_strings_are_single_line_in_both_languages() {
        assert_eq!(mesh_in(Locale::Ru).qr_scan_button, "Сканировать QR-код");
        assert_eq!(mesh_in(Locale::En).qr_scan_button, "Scan QR code");
        for loc in [Locale::Ru, Locale::En] {
            let s = mesh_in(loc);
            for label in [
                s.qr_scan_button,
                s.qr_scan_aim,
                s.qr_scan_not_nikgob,
                s.qr_scan_no_permission,
                s.qr_scan_allow,
                s.qr_scan_open_settings,
                s.qr_scan_no_camera,
                s.qr_scan_torch_on,
                s.qr_scan_torch_off,
            ] {
                // The Android scanner receives these as one newline-separated payload.
                assert!(!label.trim().is_empty() && !label.contains('\n'), "{label:?}");
            }
        }
        assert!(!mesh_in(Locale::Ru).qr_scan_no_permission.contains("Разрешите"));
    }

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
