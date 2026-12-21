# UniRay Gateway

VPN-шлюз для сети: контейнер для RouterOS (MikroTik), шаблон LXC для Proxmox VE, образ Docker или [запуск на самой OpenWrt](openwrt/README.md). Подключается к VPN, работает шлюзом для выбранных устройств сети и даёт SOCKS/HTTP-прокси. Сервер переключается в веб-интерфейсе, подписка обновляется сама.

Протоколы: всё, что умеет Xray (VLESS, VMess, Trojan, Shadowsocks, Hysteria2), а также WireGuard и AmneziaWG (до 3.1) через `uniray-engine` и NaiveProxy через официальный `naive`. Движок и `naive` работают за Xray, как в приложении: Xray пускает в них только свой трафик, а сервер отправляет мимо туннеля.

Xray собран из [форка UniRay](https://github.com/mobilitylabsorg/Xray-core/tree/uniray-v26.11.9): v26.11.9 с собственным TCP-стеком в TUN, которому форк добавляет обработку потерь на участке LAN. Стоковый v26.11.9 при 2% потерь на пути «шлюз → роутер → устройство» падает до 7 МБ/с, форк держит 94; подробности и замеры — в [README](../../docs/performance.md#tun-bbr).

Образы для armv7, arm64 и amd64:

| Файл | Для чего |
| --- | --- |
| `uniray-gateway-amd64-lxc.tar.gz`, `-arm64-lxc.tar.gz` | **Шаблон LXC для Proxmox VE**, см. [ниже](#proxmox-lxc). |
| `uniray-gateway-amd64.tar` | Docker на x86 или MikroTik на x86 (CHR). |
| `uniray-gateway-armv7-lowmem.tar` | **Для лимита 64 МБ.** Движок AmneziaWG/WireGuard с ограниченными буферами: под нагрузкой ждёт, а не растёт. Скорость та же. |
| `uniray-gateway-<arch>-openwrt.tar.gz` | **Шлюз на самой OpenWrt** (x86_64, aarch64, armv7), см. [ниже](#openwrt). |
| `uniray-gateway-<arch>-geo[-lowmem\|-lxc\|-openwrt]…` | **Те же образы с базами geosite/geoip** (+10,7 МБ), для вкладки «Сервисы», см. [ниже](#сборки-с-базами-geo-и-без). |
| `uniray-gateway-armv7.tar` | amneziawg-go как есть. Под быстрой загрузкой движок может занять 50+ МБ: только при лимите от 128 МБ. |

- Размер: ~25 МБ (на диске ~58 МБ: Xray 37 МБ, движок 9 МБ, `naive` 10 МБ и несколько библиотек glibc для него).
- Память (замер в Docker с лимитом 64 МБ, AmneziaWG 3.1, `-lowmem`): ~12 МБ в простое, пик 40 МБ при четырёх параллельных загрузках ~30 МБ/с. Обычный образ в тех же условиях упирается в 64 МБ, и ядро убивает движок.
- NaiveProxy тяжелее: сам `naive` (сетевой стек Chromium) занимает ~10 МБ в простое и больше под нагрузкой. Для Naive-серверов дайте контейнеру от 96–128 МБ (`ram-high`).
- Раздельной маршрутизации нет: всё, что роутер отправит в контейнер, идёт через VPN. Если в подписке есть правила провайдера с прямым доступом к отдельным сайтам (например, RU-домены), в контейнере они отключаются. Блокировки провайдера (например, BitTorrent) остаются.

## Сборка

```sh
scripts/build-gateway.sh                 # linux/arm/v7 → build/uniray-gateway-armv7.tar
scripts/build-gateway.sh linux/arm64     # другие варианты: linux/arm64, linux/amd64
```

Для amd64 и arm64 рядом появляется шаблон LXC `build/uniray-gateway-<arch>-lxc.tar.gz`, для каждой платформы — архив для OpenWrt `build/uniray-gateway-<arch>-openwrt.tar.gz` (в armv7 движок `lowmem`). Xray собирается из форка (`scripts/build-xray.sh`, нужен Go; нужную версию `GOTOOLCHAIN=auto` скачает сам).

Нужны Docker с buildx, Go 1.25+ (движок), [cargo-zigbuild](https://github.com/rust-cross/cargo-zigbuild) (`cargo install cargo-zigbuild`), Zig (`pip install ziglang` или пакет из дистрибутива), `readelf` (binutils) и цели Rust: `rustup target add armv7-unknown-linux-musleabihf aarch64-unknown-linux-musl`.

Каждая платформа даёт два образа: `build/uniray-gateway-<arch>.tar` и `build/uniray-gateway-<arch>-lowmem.tar`. `NAIVE=0 scripts/build-gateway.sh` собирает без `naive` и glibc (меньше на ~11 МБ, без Naive-серверов). Движок в `-lowmem` собирается с `ENGINE_LOWMEM=1` (тег `uniray_lowmem` нашего форка amneziawg-go: не больше 384 буферов на пул, см. `scripts/build-engine.sh`).

Готовые образы для armv7, arm64 и amd64, шаблоны LXC и архивы для OpenWrt собирает CI (`.github/workflows/build.yml`): они лежат в артефакте `uniray-gateway` каждого запуска и в релизах.

## Сборки с базами geo и без

Каждый образ собирается в двух вариантах (`GEO=both scripts/build-gateway.sh`; без `GEO` собирается только вариант без баз, `GEO=1` — только с базами):

- **Без баз** (`uniray-gateway-<arch>…`, по умолчанию): для слабых роутеров и контейнеров с лимитом 64 МБ и меньше. Вкладка «Сервисы» показывает сервисы, которым нужны `geosite:`/`geoip:`, как недоступные, и подсказывает поставить вариант с базами.
- **С базами** (`uniray-gateway-<arch>-geo…`, например `uniray-gateway-amd64-geo.tar`, `uniray-gateway-arm64-geo-lxc.tar.gz`, `uniray-gateway-amd64-geo-openwrt.tar.gz`): `geosite.dat` и `geoip.dat` лежат в `/usr/share/xray` (`XRAY_LOCATION_ASSET`). Базы те же, что в настольном приложении: из релиза Xray, версия и SHA-256 закреплены в `scripts/fetch-xray.sh`.

Цена баз: **+10,7 МБ** в образе (geosite 7,8 МБ, geoip 3,0 МБ) и память Xray. Замер (Xray v26.11.9 на x86-64, `GOMEMLIMIT=40MiB`): 31,5 МБ RSS без баз, 33 МБ с правилами на все сервисы каталога; без лимита Go 30 МБ против 36 МБ. То есть до +6 МБ ОЗУ при всех выбранных сервисах, меньше при нескольких. На ARM-роутерах цифры могут отличаться; на 64 МБ с `-lowmem` берите вариант без баз.

## Установка на MikroTik

Пример: контейнер в отдельной сети `192.168.254.0/24`, файлы на `usb1`. Адреса и пути подставьте свои.

```routeros
# Сеть для контейнера
/interface/bridge add name=Bridge-Docker port-cost-mode=short
/ip/address add address=192.168.254.1/24 interface=Bridge-Docker network=192.168.254.0
/interface/veth add address=192.168.254.4/24 gateway=192.168.254.1 name=UNIRAY
/interface/bridge/port add bridge=Bridge-Docker interface=UNIRAY

# Подписка (или ссылки: SRV1="vless://...", SRV2=...)
/container envs add list=UNIRAY key=SUB value="https://..."
# Пароль на веб-интерфейс (по желанию)
/container envs add list=UNIRAY key=WEB_PASSWORD value="придумайте-пароль"

# Папка для выбранного сервера и копии подписки между перезапусками (по желанию)
/container mounts add list=UNIRAY_DATA src=/usb1/uniray dst=/data

# Загрузите uniray-gateway-armv7-lowmem.tar на роутер (Files), затем:
/container add file=usb1/uniray-gateway-armv7-lowmem.tar interface=UNIRAY envlists=UNIRAY mountlists=UNIRAY_DATA \
    root-dir=/usb1/docker/uniray dns=77.88.8.8,1.1.1.1 logging=yes start-on-boot=yes
/container start [find interface=UNIRAY]
```

Веб-интерфейс: `http://192.168.254.4:9090`. Прокси: `192.168.254.4:1080` (SOCKS5 и HTTP).

Без `mountlists` контейнер тоже работает, но после перезапуска выберет сервер заново (переменная `SERVER` или первый в списке) и скачает подписку с нуля. HWID при этом не меняется: он считается от MAC-адреса veth.

### DNS

Через `dns=` контейнера Xray находит адреса VPN-серверов. Эти DNS-серверы контейнер всегда опрашивает напрямую, мимо туннеля. **Если у роутера мобильный аплинк (LTE)**, укажите DNS оператора: в режиме «белых списков» другие серверы могут не отвечать. Всё остальное — DNS клиентов, трафик, DoH — идёт через VPN.

## Как направить устройства через контейнер

Роутер помечает трафик выбранных устройств и отправляет его на `192.168.254.4`, остальной идёт как обычно.

```routeros
/routing table add name=to-uniray fib
/ip route add dst-address=0.0.0.0/0 gateway=192.168.254.4 routing-table=to-uniray

# Кого пускать через VPN: отдельные устройства или вся сеть
/ip firewall address-list add list=via-uniray address=192.168.88.0/24
# Что никогда не отправлять в VPN: локальные сети
/ip firewall address-list
add list=not-via-uniray address=10.0.0.0/8
add list=not-via-uniray address=172.16.0.0/12
add list=not-via-uniray address=192.168.0.0/16

/ip firewall mangle
add chain=prerouting src-address-list=via-uniray dst-address-list=!not-via-uniray \
    connection-state=new action=mark-connection new-connection-mark=uniray passthrough=yes
add chain=prerouting connection-mark=uniray src-address-list=via-uniray \
    action=mark-routing new-routing-mark=to-uniray passthrough=no

# FastTrack пропускает mangle: без этого часть пакетов пойдёт мимо VPN
/ip firewall filter set [find action=fasttrack-connection] connection-mark=no-mark
```

Исходящий трафик самого контейнера к VPN-серверам идёт с адреса `192.168.254.4` и выходит в интернет через обычный masquerade.

> Похожая схема (своя таблица маршрутизации, mangle по спискам адресов, FastTrack только для непомеченных соединений) работает вживую на hAP ac³ с RouterOS 7.24. Сам контейнер проверен ещё и в Docker с лимитом 64 МБ: шлюз для соседнего контейнера, прокси-порт, балансировщики.

### Скорость на роутере

На слабом роутере скорость упирается в процессор: Xray шифрует трафик сам. На hAP ac³ (4 × Cortex-A7, 32-битный ARM без аппаратного AES) VLESS Reality даёт ~1,2 МБ/с, NaiveProxy (BoringSSL с NEON) — 6–8 МБ/с. Если нужно больше, поставьте шлюз на x86 или arm64 в той же сети ([Proxmox](#proxmox-lxc), Docker), а роутер будет только отправлять туда трафик: тот же сервер на x86 даёт 40+ МБ/с.

<a id="proxmox-lxc"></a>
## Proxmox VE (LXC)

Шаблон `uniray-gateway-amd64-lxc.tar.gz` (или `-arm64-`) — корневая файловая система образа с `/sbin/init`. Контейнер непривилегированный, ему нужен только `/dev/net/tun`.

```sh
# На хосте Proxmox
cp uniray-gateway-amd64-lxc.tar.gz /var/lib/vz/template/cache/
pct create 113 local:vztmpl/uniray-gateway-amd64-lxc.tar.gz \
  --ostype unmanaged --arch amd64 --unprivileged 1 \
  --hostname uniray --cores 2 --memory 512 --swap 0 \
  --rootfs local-lvm:1 \
  --net0 name=eth0,bridge=vmbr0,ip=192.168.88.113/24,gw=192.168.88.1,firewall=0 \
  --dev0 /dev/net/tun --onboot 1
```

В `/etc/pve/lxc/113.conf` допишите сеть (в контейнере нет своих сетевых скриптов, интерфейс поднимает LXC), остановку по SIGTERM и переменные:

```
lxc.net.0.flags: up
lxc.net.0.ipv4.address: 192.168.88.113/24
lxc.net.0.ipv4.gateway: 192.168.88.1
lxc.signal.halt: SIGTERM
lxc.environment.runtime: GOMEMLIMIT=256MiB
lxc.environment.runtime: GOGC=100
lxc.environment.runtime: SUB1=https://...
lxc.environment.runtime: WEB_PASSWORD=...
```

- `GOMEMLIMIT` и `GOGC` в образе рассчитаны на роутер с 64 МБ (40 МиБ и 50): на сервере их стоит поднять, иначе сборщик мусора зря тратит процессор.
- Значения пишутся без кавычек: LXC оставляет их в строке.
- `lxc.environment.runtime` есть в LXC от Proxmox; в обычном LXC (без Proxmox) тот же смысл у `lxc.environment`. Там же нужен `lxc.include = /usr/share/lxc/config/common.conf` (монтирует `/proc`, `/sys`, `/dev`: в шаблоне они пустые), без него шлюз не стартует. Проверено на обычном LXC 6.0 (Debian) для amd64 и arm64.
- DNS: если `/etc/resolv.conf` в контейнере пуст, шлюз берёт DNS-сервером шлюз по умолчанию (`192.168.88.1`). Свой сервер — файлом `/etc/resolv.conf` в контейнере (`pct mount 113`).
- `firewall=0`: firewall Proxmox не должен мешать пересылке чужого трафика через контейнер.
- Proxmox 9.1+ при создании из шаблона может сам прописать `entrypoint: /usr/bin/uniray-gateway` и `lxc.environment.runtime` — это то же самое.

### Роутер: трафик в шлюз в той же сети

Разметка и таблица маршрутизации — как [для контейнера на MikroTik](#как-направить-устройства-через-контейнер), только шлюз маршрута — адрес LXC. Шлюз стоит в той же подсети, что и устройства, поэтому нужно ещё три вещи:

```routeros
/ip route add dst-address=0.0.0.0/0 gateway=192.168.88.113 routing-table=to-uniray

# 1. Ответы шлюза должны идти через роутер, а не прямо устройству: иначе
#    роутер видит только половину соединения, conntrack помечает пакеты как
#    invalid, и «drop invalid» их выбрасывает.
/ip firewall nat add chain=srcnat action=masquerade connection-mark=uniray     out-interface=bridge comment="uniray: replies through the router"

# 2. Сам шлюз не заворачивать в себя же.
/ip firewall address-list add list=not-via-uniray address=192.168.88.113

# 3. Не подсказывать устройствам ходить к шлюзу напрямую (ICMP redirect):
#    принявшее redirect устройство переключает уже открытые соединения в обход
#    NAT, и шлюз их не узнаёт.
/ip settings set send-redirects=no
```

`bridge` — интерфейс локальной сети роутера. `send-redirects` — общая настройка роутера; redirect'ы полезны, только когда трафику выгодно обходить роутер, а в этой схеме он как раз должен идти через него.

## OpenWrt

Шлюз ставится на сам роутер, без контейнера: архив `uniray-gateway-<arch>-openwrt.tar.gz` распаковывается в `/opt/uniray`, запускает его init-скрипт procd, настройки лежат в `/etc/config/uniray-gateway` (`uci`). Установка по шагам, обновление и удаление — в [openwrt/README.md](openwrt/README.md).

| Архитектура роутера | Архив |
| --- | --- |
| `aarch64_*` | `uniray-gateway-arm64-openwrt.tar.gz` |
| `arm_cortex-a7`, `arm_cortex-a9` | `uniray-gateway-armv7-openwrt.tar.gz` |
| `x86_64` | `uniray-gateway-amd64-openwrt.tar.gz` |

- Нужны OpenWrt 22.03+ (fw4), ~45 МБ на диске (можно на USB) и ~35–50 МБ ОЗУ. Для MIPS сборки нет.
- Чтобы устройства LAN ходили через VPN, нужна [зона фаервола для `uniray0`](openwrt/README.md#фаервол-пустить-сеть-в-туннель).
- Kill switch нет: пока шлюз остановлен, трафик идёт мимо VPN, см. [«Что учесть»](openwrt/README.md#что-учесть).
- Naive-серверы не работают (`naive` собран под glibc): для них нужен контейнер.

## Переменные

| Переменная | По умолчанию | Что делает |
| --- | --- | --- |
| `SUB`, `SUB1`, `SUB_…` | — | URL подписок |
| `SRV`, `SRV1`, `SRV_…` | — | Ссылки на серверы (`vless://`, `vmess://`, `trojan://`, `ss://`, `hysteria2://`, `wireguard://`, `vpn://` AmneziaVPN, `naive+https://`, `naive+quic://`). Конфиг AmneziaWG `.conf` можно отдать подпиской (`SUB`) |
| `SERVER` | первый | Сервер при первом запуске: часть названия |
| `WEB_PORT` | `9090` | Порт веб-интерфейса |
| `WEB_PASSWORD` | — | Пароль веб-интерфейса (HTTP Basic, любое имя). Если не задан, страница предложит создать пароль сама (см. «Пароль страницы») |
| `MIXED_PORT` | `1080` | Порт SOCKS5/HTTP-прокси |
| `TUN` | `true` | Режим шлюза; `false` — только прокси |
| `TUN_CLIENTS` | — | Только эти устройства сети (адреса или IPv4-подсети через пробел или запятую) идут через туннель, по policy routing. Если не задано, через туннель идёт весь перенаправленный трафик |
| `UPDATE_INTERVAL` | из подписки, иначе 12 | Часы между обновлениями подписки |
| `SEND_HWID` | `true` | Отправлять HWID (нужен для панелей с лимитом устройств, Remnawave) |
| `HWID` | от MAC veth | Задать HWID вручную |
| `DEVICE_MODEL` | `MikroTik` | Модель устройства для панели |
| `REMOTE_DNS` | `https://1.1.1.1/dns-query` | DNS через VPN |
| `DIRECT_DNS` | `localhost` (= `dns=` контейнера) | DNS для адресов VPN-серверов |
| `LOG_LEVEL` | `warning` | Уровень журнала Xray |
| `DATA_DIR` | `/data` | Куда сохранять выбор, подписку, правила и выбор сервисов |
| `ACCESS_LOG` | `true` | Журнал подключений для страницы «Подключения». Хранится только в памяти (во флеш не пишется); `false` выключает его и в Xray |
| `ACCESS_LINES` | `1000` | Сколько последних подключений держать в памяти (50–10000), старые вытесняются |
| `HOT_RULES` | `true` (в `-lowmem` — `false`) | Применять изменения правил без перезапуска Xray (см. «Подключения и сервисы»); `false` — перезапуск на каждое изменение |
| `XRAY_LOCATION_ASSET` | рядом с `xray` | Где лежат `geosite.dat` и `geoip.dat` (см. «Подключения и сервисы») |
| `ENGINE_BIN`, `NAIVE_BIN` | `/usr/bin/uniray-engine`, `/usr/bin/naive` | Движок и `naive`; без них WireGuard/AmneziaWG и Naive-серверы пропускаются |

## Подключения и сервисы

В веб-интерфейсе, кроме серверов, две вкладки:

- **Подключения**: недавние подключения (по журналу доступа Xray), по одной строке на адрес и устройство, которое его запросило. Кнопки «Напрямую / VPN / Блок» создают правило для адреса; повторное нажатие на выбранное снимает его. Список живёт в памяти и пропадает при перезапуске. В режиме TUN журнал доступа Xray называет адрес по IP (до распознавания имени), поэтому шлюз запускает Xray с уровнем `info`, берёт из его строк домен, который Xray определил по TLS/HTTP/QUIC (SNI, Host), и подставляет его в строку; строки `info` в журнал контейнера не попадают, пока не задан `LOG_LEVEL=info`. Соединения без распознанного имени (например, HTTP-запрос по IP) остаются IP-адресами.
- **Сервисы**: готовые наборы адресов (YouTube, Telegram, Steam, игры и другие), для каждого «Авто / Напрямую / VPN / Блок». Раздел 18+ открывается после подтверждения возраста.

Правила и выбор сервисов сохраняются в `DATA_DIR` (без него действуют до перезапуска контейнера). Серия нажатий подряд применяется один раз (через 3 с после последнего). Правила **применяются без перезапуска Xray**: шлюз собирает конфиг заново и заменяет набор правил через routing API работающего ядра (`xray api adrules`, служебный gRPC на `127.0.0.1`, только `RoutingService`). Новые подключения идут по новым правилам сразу, сеть не прерывается; уже открытые соединения доживают по старому маршруту. Исключение: правило «Напрямую» для **домена** (и сервис с выбором «Напрямую») меняет и DNS (такие домены резолвит прямой DNS-сервер), а DNS API не меняет. Тогда, как и при любой ошибке API, ядро перезапускается, **и сеть прервётся на 2–3 секунды**. Правила для IP-адресов, «VPN» и «Блок» перезапуска не требуют. Страница об этом предупреждает. `HOT_RULES=0` возвращает перезапуск на любое изменение: вспомогательный процесс `xray api` на долю секунды занимает ещё ~30 МБ ОЗУ, что на контейнере с жёстким лимитом 64 МБ под нагрузкой может быть лишним. Правила действуют, когда выбран сервер из подписки или ссылки; у сервера с собственным конфигом провайдера (`Config`) маршрутизация остаётся провайдерской.

Большинство сервисов описаны через `geosite:`/`geoip:`. Без `geosite.dat` и `geoip.dat` работают только сервисы с обычными доменами (например, Claude), остальные в списке помечены как недоступные, а страница подсказывает, какой вариант поставить. Чтобы включить все, возьмите [сборку с базами](#сборки-с-базами-geo-и-без) (`-geo`) или положите обе базы рядом с `xray` или в каталог из `XRAY_LOCATION_ASSET` (те же файлы, что в сборке, — из релиза Xray; можно и [v2fly/domain-list-community](https://github.com/v2fly/domain-list-community) с [v2fly/geoip](https://github.com/v2fly/geoip)) и перезапустите шлюз.

## Пароль страницы

Страница меняет маршрутизацию, поэтому пароль на неё стоит поставить, но он **не обязателен**:

- `WEB_PASSWORD` (в OpenWrt `web_password`) задан: страница и API закрыты HTTP Basic (любое имя пользователя). Это самый приоритетный способ, со страницы такой пароль не меняется.
- Не задан и пароль со страницы не создавали: страница открыта всем в сети и сверху показывает плашку «Страница открыта всем в сети — задайте пароль». Кнопка «Задать пароль» создаёт стойкий случайный пароль (24 символа, 120 бит), **показывает его один раз** и сохраняет только солёный хэш SHA-256 в `DATA_DIR/web-auth.json` (права 0600). Дальше страница и API требуют HTTP Basic с этим паролем (любое имя). «Не напоминать» убирает плашку (запоминается там же); страница остаётся открытой.
- Без `DATA_DIR` пароль со страницы живёт только до перезапуска, и страница после него снова открыта: страница предупреждает об этом. Забыли пароль — удалите `web-auth.json` (или задайте `WEB_PASSWORD`).
- Пока пароля нет, кнопку нажать может любой, кто открыл страницу: кто успел первым, тот и узнал пароль. Если порт виден не только вам, задайте `WEB_PASSWORD` заранее.

Запросы на изменение (`POST`) принимаются только с `Content-Type: application/json`, и, если браузер указывает источник (`Origin`, `Sec-Fetch-Site`), только со страницы самого шлюза. Поэтому чужая страница в браузере не может ни менять правила, ни задать пароль, даже если в браузере сохранён вход. `curl` и подобные инструменты этих заголовков не шлют и проходят.
