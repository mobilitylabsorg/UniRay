<div align="center">

<img src="src-tauri/icons/128x128@2x.png" width="112" alt="UniRay">

# UniRay

**Кроссплатформенный VPN-клиент на ядре [Xray](https://github.com/XTLS/Xray-core) с корпоративными сетями рядом**<br>
VLESS · VMess · Trojan · Shadowsocks · Hysteria2 · WireGuard · AmneziaWG · NaiveProxy · OpenVPN · Check Point

[![Build](https://github.com/mobilitylabsorg/UniRay/actions/workflows/build.yml/badge.svg)](https://github.com/mobilitylabsorg/UniRay/actions/workflows/build.yml)
![Tauri 2](https://img.shields.io/badge/Tauri-2-24C8DB?logo=tauri&logoColor=white)
![Rust](https://img.shields.io/badge/Rust-core-000000?logo=rust)
![Vue 3](https://img.shields.io/badge/Vue-3-4FC08D?logo=vuedotjs&logoColor=white)

</div>

## Платформы

| | VPN | Корпоративные сети | Пакет |
| --- | :---: | :---: | --- |
| 🐧 **Linux** | ✅ прокси, TUN | ✅ | AppImage |
| 🪟 **Windows** 10+ | ✅ прокси, TUN (Wintun) | ✅ | установщик, портативный zip |
| 🍎 **macOS** | ✅ прокси, TUN | ✅ OpenVPN · 🟡 Check Point | DMG (Apple Silicon, Intel) |
| 🤖 **Android**, Android TV | ✅ VPN, Stealth (root) | ✅ в режиме VPN | APK (arm64, armv7) |
| 📡 **Шлюз**: MikroTik, Proxmox, OpenWrt, Docker | ✅ | — | контейнер, шаблон LXC, архив для [OpenWrt](docker/gateway/openwrt/README.md) — [подробнее](docker/gateway/README.md) |
| 📱 iOS | ❌ | ❌ | — |

✅ проверено вживую · 🟡 собирается, вживую не проверено · ❌ нет

## Возможности

- 📥 **Импорт** ссылок `vless://`, `vmess://`, `trojan://`, `ss://`, `hysteria2://`, `wireguard://`, `naive+https://`, ключей AmneziaVPN `vpn://`, `.conf` и JSON — текстом, из буфера, файла или QR-кода.
- 🔄 **Подписки** с трафиком, сроком и автообновлением; `x-hwid` для панелей с лимитом устройств.
- 🔒 **Kill Switch для macOS и Windows** включается в настройках. Защита начинает действовать при запуске TUN и сохраняется после обрыва, отключения и выхода из приложения. Для восстановления обычного доступа откройте UniRay и выключите Kill Switch. На macOS правила живут в отдельном PF-якоре (при активации и переподключении сбрасываются существующие состояния PF), на Windows — в группе правил брандмауэра с временной сменой исходящей политики на Block. Разрешены туннель, loopback, служебный обмен DHCP и IPv6, а также соединения с указанными узлами и DNS.
- 🧭 **Маршрутизация**: всё через VPN, локальная сеть или RU напрямую, свои правила.
- 🏢 **Корпоративные сети** рядом с VPN — OpenVPN и Check Point, несколько сразу, [см. ниже](#корпоративные-сети).
- 🤖 **MCP** для ИИ-агентов (Claude Code и др.): состояние и включение корпоративных сетей, [см. ниже](#mcp).
- 🔁 **Автообновление** из релизов GitHub (Linux AppImage, Windows, macOS); Android предлагает APK.
- 📊 Задержка, скорость, трафик, журнал ядра, проверка доступности сервисов, тест скорости.
- 🕵️ **Stealth на Android** (root): без VpnService, `tun0` и VPN-транспорта.

## Установка

Сборки — в [релизах](https://github.com/mobilitylabsorg/UniRay/releases).

- **Linux** — `chmod +x UniRay_*.AppImage` и запуск. TUN запрашивает права через `pkexec` (нужен polkit-агент). Системный прокси ставится через `gsettings`; где его нет — TUN или прокси вручную.
- **Windows** — установщик или портативный zip; TUN запрашивает права администратора.
- **macOS** — перетащите в «Программы». Приложение не подписано сертификатом Apple: при первом запуске откройте его через контекстное меню «Открыть» или выполните `xattr -cr /Applications/UniRay.app`.
- <a id="android"></a>**Android** — `UniRay-android-arm64.apk` для телефонов, `armv7` для большинства ТВ-приставок (у них 32-битный Android). Сборка для Google Play (`dev.uniray.app.play`) ставится рядом и не содержит stealth и блокировки рекламы — их не допускают правила Play. На ТВ подписку удобно отправить с телефона по QR-коду из «Серверы → Добавить».
- **Шлюз для сети** — MikroTik, Proxmox и Docker: [docker/gateway/README.md](docker/gateway/README.md); на самом роутере с OpenWrt (`uniray-gateway-<arch>-openwrt.tar.gz`): [docker/gateway/openwrt/README.md](docker/gateway/openwrt/README.md).

## Корпоративные сети

Рабочий VPN рядом с обычным: сети и домены компании идут через него, остальное — как обычно. Добавляются в «Маршрутах».

- **OpenVPN** — профиль `.ovpn` (OpenVPN Connect, Tunnelblick, Viscosity), логин и пароль. Одноразовый код (TOTP) считается из сохранённого ключа (base32 или `otpauth://`) при каждом подключении: вместо пароля, после него или отдельным ответом на запрос сервера (`static-challenge`, `CRV1` или `CR_TEXT`). Клиентский сертификат может лежать на аппаратном ключе, [см. ниже](#аппаратный-ключ).
- **Check Point** — Remote Access (IPsec, IKEv1) с сертификатом `.p12`/`.pfx`, логином и паролем.

Главная кнопка включает VPN вместе с сетями, у которых стоит «Подключать вместе с VPN», и выключает всё. У каждой сети своя кнопка питания под главной: она подключает сеть сразу — к VPN или без него (тогда остальной трафик идёт напрямую). Маршруты, DNS и домены приходят с сервера, к ним можно добавить свои.

<a id="аппаратный-ключ"></a>
### Вход по аппаратному ключу (OpenVPN)

Сертификат и закрытый ключ — на брелоке с PIV (YubiKey и совместимые, например ZeBrains Key) или на смарт-карте; ключ не покидает брелок, подписи делает он сам (OpenVPN 3 External PKI). Включается само, если в профиле есть строки OpenVPN 2 `pkcs11-providers` / `pkcs11-id`, или переключателем «Сертификат с аппаратного ключа» в параметрах сети — для профиля без них. PIN спрашивается, когда сеть подключается, и хранится только в памяти приложения, пока сеть подключена: перезапуски соединения (сервер прислал новые маршруты, другой сервер VPN, переподключение) его не спрашивают. На диск он не пишется; забывается при отключении сети, неверном PIN и когда ключ вынут или заменён другим. Касание брелок просит на каждый вход («Коснитесь ключа» вверху окна). Неверный PIN не повторяется сам: сообщение покажет, сколько попыток осталось. Если ключ выключен, а сервер требует клиентский сертификат, сеть скажет об этом, а не будет молча переподключаться.

Какой сертификат берётся: слот, названный в `pkcs11-id` (на Linux), иначе слот 9a (PIV Authentication); если сертификатов несколько — выпущенный CA из `<ca>` или `<extra-certs>` профиля, иначе первый (в журнале видно, какой).

Цепочка: если сертификат на ключе выпущен промежуточным CA, а сервер знает только корень, UniRay отправляет серверу и промежуточный. Откуда он берётся: из блока `<extra-certs>` профиля (штатная директива OpenVPN, файл `extra-certs` при импорте встраивается в профиль) или из `<ca>` профиля; если там его нет — с самого ключа (сертификат CA в другом слоте PIV) или из хранилища сертификатов системы (macOS, Windows). Удобнее всего положить промежуточный CA в профиль:

```
<extra-certs>
-----BEGIN CERTIFICATE-----
… промежуточный CA (у админских брелоков ZeBrains — zb-admin-dev-ca) …
-----END CERTIFICATE-----
</extra-certs>
```

- **Linux**: нужна служба смарт-карт `pcscd` (пакет `pcsclite` / `pcscd` и драйвер `ccid`): `sudo systemctl enable --now pcscd.socket`. OpenSC и модули PKCS#11 не нужны — UniRay говорит с брелоком напрямую.
- **macOS**: ничего ставить не нужно — встроенная поддержка PIV (CryptoTokenKit). Брелок должен быть виден системе (например, в «Связке ключей»).
- **Windows**: ничего ставить не нужно — встроенный драйвер PIV; сертификат брелока Windows кладёт в личное хранилище пользователя сама, после того как увидит ключ.

<a id="mcp"></a>
## MCP для ИИ-агентов

«Настройки → ИИ-агенты (MCP)» включает MCP-сервер на `127.0.0.1` (только десктоп). Он требует токен из настроек; там же готовая команда:

```sh
claude mcp add --transport http uniray http://127.0.0.1:10819/mcp --header "Authorization: Bearer <токен>"
```

Инструменты: `status`, `corp_connect` и `corp_disconnect` по имени или id сети.

## Известные проблемы

- **TUN на macOS** (интерфейс — первый свободный `utunN`, DNS сетевых служб на время подключения направляется в туннель и потом возвращается) на Mac ещё не проверялся.
- **Linux без systemd-resolved.** В TUN системный DNS остаётся на DNS сети, мимо туннеля, и внутренние домены корпоративных сетей не находятся: в журнале будет «no systemd-resolved». Обход — режим прокси.
- **Корпоративные сети на macOS**. OpenVPN проверен в ежедневной работе: два рабочих шлюза одновременно в режиме TUN с Kill Switch, часовая смена ключей и переподключение после обрывов. Check Point на macOS вживую не проверен.
- **Корпоративные сети на Android** — только в режиме VPN, не в stealth.
- **Check Point** проверен на одном шлюзе (Endpoint Security, сертификат + пароль). Подключается только напрямую, не через сервер VPN. Другие способы входа (SAML, MFA) не проверялись.
- **OpenVPN**: для входа с LDAP и TOTP выберите «Пароль + код», если сервер ждёт их в одном поле, или «Ответ на запрос сервера», если код запрашивается отдельно. Профили с `auth-user-pass` могут работать без клиентского сертификата. Стенд macOS можно повторить командой `python3 engine/e2e/ovpn_macos.py` после сборки sidecar-программ и установки Homebrew-пакетов `openvpn` (2.7+) и `openldap`.
- **Неверный пароль** корпоративной сети не повторяется, чтобы не заблокировать учётную запись: после исправления пароля подключите сеть заново.
- **Аппаратный ключ** проверен на Linux (настоящее ядро OpenVPN 3 и сервер OpenVPN 2 с программной заменой брелока; с настоящим брелоком — сценарием `engine/e2e/ovpn_hardware_key.sh`). macOS и Windows собраны, но с брелоком не проверялись. Сервер переподписывает сессию раз в `reneg-sec` (по умолчанию час) — каждый раз нужно касание; если его не будет, сеть отключится до переподключения.
- **Автообновление** ставит само только AppImage, установщик Windows и приложение macOS; портативная версия и другие сборки Linux только показывают ссылку.
- **macOS** без сертификата Apple Developer: Gatekeeper предупреждает при первом запуске.
- **iOS** не подключается: нужно расширение Network Extension и платный аккаунт Apple.
- **WireGuard/AmneziaWG**: upload с BBRv3 и обработка потерь в TUN шлюза проверены на стендах, на живых каналах — частично. Замеры — в [docs/performance.md](docs/performance.md).

## Как это устроено

```
 приложения ──► Xray (TUN / прокси, маршрутизация, DNS) ──► сервер VLESS, Trojan, …
                  ├─ SOCKS5 ──► uniray-engine ──► WireGuard / AmneziaWG, naive
                  └─ SOCKS5 ──► uniray-engine ──► uniray-ovpn / uniray-cp ──► корпоративная сеть
```

Xray впереди всегда: серверы, которых он не умеет, и корпоративные сети работают через движок `uniray-engine` (Go, userspace-стек gVisor), а клиенты OpenVPN (`uniray-ovpn`, ядро OpenVPN 3) и Check Point (`uniray-cp`, snx-rs) отдают ему пакеты без TUN. В режиме TUN Xray и движки запускает `uniray-helper` с правами администратора.

| Путь | Что там |
| --- | --- |
| `crates/uniray-core` | разбор ссылок и подписок, конфиг Xray, корпоративные сети, TOTP |
| `crates/uniray-helper` | привилегированный супервизор для TUN |
| `crates/uniray-gateway` | шлюз для сети и его веб-интерфейс |
| `engine` | `uniray-engine` (Go) |
| `ovpn`, `cp` | клиент OpenVPN и патчи snx-rs |
| `src-tauri`, `src` | приложение (Tauri 2) и интерфейс (Vue 3) |

Сборка, тесты, CI и iOS — [docs/development.md](docs/development.md).

## Лицензия

[GPL-3.0-only](LICENSE). Движок `uniray-engine` — [AGPL-3.0](https://www.gnu.org/licenses/agpl-3.0.html): в нём BBRv3 и патч gVisor из [apoxy-dev/ccsim](https://github.com/apoxy-dev/ccsim) (форк [mobilitylabsorg/gvisor](https://github.com/mobilitylabsorg/gvisor/tree/uniray)). Клиент Check Point `uniray-cp` — отдельная программа на [snx-rs](https://github.com/ancwrd1/snx-rs) и [isakmp](https://github.com/ancwrd1/isakmp) (AGPL-3.0) с нашими изменениями из `cp/*.patch`. Сторонние компоненты сохраняют свои лицензии: Xray-core — MPL-2.0, OpenVPN 3 — MPL-2.0 или AGPL-3.0 (с исключением для OpenSSL), amneziawg-go — MIT, gVisor — Apache-2.0, NaiveProxy — BSD-3-Clause, Wintun — свои условия.
