# UniRay Gateway на OpenWrt

Два способа, оба на роутере с достаточным местом и памятью (Xray 32 МБ + движок 10 МБ на диске, ~35-50 МБ памяти).

| Способ | Что получается |
| --- | --- |
| **Шлюз на самом роутере** (архив `uniray-gateway-<arch>-openwrt.tar.gz`, init-скрипт procd) | Роутер и сети за ним идут через VPN. Подходит для OpenWrt 22.03+ с fw4/nftables, `opkg` (до 24.10) и `apk` (25.12+). Ниже. |
| **Контейнер Docker** (пакеты `dockerd`, `docker`) | Образ из [README шлюза](../README.md) как на MikroTik: свой адрес в сети, устройства направляются в него политикой маршрутизации (`pbr` или `ip rule`). Не проверялось. |

## Какой архив

| Архитектура роутера (`uname -m` / `opkg print-architecture` / `apk --print-arch`) | Архив |
| --- | --- |
| `x86_64` | `uniray-gateway-amd64-openwrt.tar.gz` |
| `aarch64_*` (mediatek filogic, rockchip, mvebu cortexa72, bcm27xx) | `uniray-gateway-arm64-openwrt.tar.gz` |
| `arm_cortex-a7`, `arm_cortex-a9` (ipq40xx, mvebu cortexa9, ...) | `uniray-gateway-armv7-openwrt.tar.gz` (движок `lowmem`) |

Каждый архив есть и в варианте с базами geosite/geoip: `uniray-gateway-<arch>-geo-openwrt.tar.gz` (+10,7 МБ на диске, до +6 МБ ОЗУ; подробности в [README шлюза](../README.md#сборки-с-базами-geo-и-без)). Для роутеров с 64 МБ ОЗУ и меньше берите архив без `-geo`.

MIPS и другие архитектуры не собираются (см. таблицу выше). Naive-серверы тоже недоступны (`naive` собран под glibc, на musl он не запускается): для них нужен контейнер. Остальное, включая WireGuard/AmneziaWG через `uniray-engine`, работает.

## Установка

Файлы лежат в `/opt/uniray` (можно примонтировать туда USB-диск или поставить симлинк: на флеше роутера 45 МБ могут не поместиться). Сертификаты берутся у системы.

```sh
# OpenWrt 24.10 и старше (менеджер пакетов opkg):
opkg update && opkg install ca-bundle kmod-tun
# OpenWrt 25.12 и новее (apk вместо opkg):
apk update && apk add ca-bundle kmod-tun
# архив скопируйте на роутер (scp -O), затем:
tar -xzf /tmp/uniray-gateway-amd64-openwrt.tar.gz -C /
cp /opt/uniray/uniray-gateway.init /etc/init.d/uniray-gateway
[ -e /etc/config/uniray-gateway ] || cp /opt/uniray/uniray-gateway.config /etc/config/uniray-gateway
chmod 600 /etc/config/uniray-gateway
```

Подписка и настройки (`uci`, как всё на OpenWrt; имена параметров — как переменные в [README шлюза](../README.md#переменные), строчными буквами):

```sh
uci add_list uniray-gateway.main.sub='https://...'    # или srv='vless://...'
uci set uniray-gateway.main.web_password='придумайте-пароль'
uci set uniray-gateway.main.enabled=1
uci commit uniray-gateway
/etc/init.d/uniray-gateway enable
/etc/init.d/uniray-gateway start
```

Журнал — `logread -e uniray`. Веб-интерфейс — `http://<адрес роутера>:9090`, прокси — `:1080` (SOCKS5 и HTTP). Выбор сервера и копия подписки сохраняются в `/etc/uniray-gateway` (`option data_dir`).

**Порты веб-интерфейса и прокси открыты на всех интерфейсах роутера**, и в зоне wan они закрыты только правилами фаервола по умолчанию (input = REJECT). Если фаервол изменён, задайте `web_password`. Без него страница открыта всем в сети и сама предлагает создать пароль (плашка наверху; хэш лежит в `data_dir`, см. [«Пароль страницы»](../README.md#пароль-страницы)).

## Фаервол: пустить сеть в туннель

В режиме TUN шлюз создаёт интерфейс `uniray0` и направляет в него весь внешний трафик, и от самого роутера, и транзитный из LAN (локальные диапазоны и сам VPN-сервер идут мимо). fw4 про `uniray0` ничего не знает и пересылку из LAN в него отбрасывает (`forward` по умолчанию drop). Нужна зона:

```sh
uci add firewall zone
uci set firewall.@zone[-1].name='uniray'
uci add_list firewall.@zone[-1].device='uniray0'
uci set firewall.@zone[-1].input='REJECT'
uci set firewall.@zone[-1].output='ACCEPT'
uci set firewall.@zone[-1].forward='REJECT'
uci add firewall forwarding
uci set firewall.@forwarding[-1].src='lan'
uci set firewall.@forwarding[-1].dest='uniray'
uci commit firewall
/etc/init.d/firewall restart
```

Маскарад (`masq`) не нужен: Xray завершает соединения сам.

Проверено: OpenWrt 23.05.5 (x86-64, procd, netifd и fw4 в контейнере Docker), **24.10.8 (opkg) и 25.12.6 (apk)** (x86-64, виртуальная машина под KVM). Установка по этой инструкции, устройство из LAN ходит через VPN, пока шлюз работает (без зоны соединения получают отказ), шлюз поднимается сам после перезагрузки, правила со страницы «Подключения» действуют, удаление по инструкции ниже убирает всё.

## Что учесть

- **Kill switch нет.** Пока шлюз остановлен или не поднял туннель, трафик роутера и LAN идёт по обычному маршруту, мимо VPN. Нужна строгая блокировка: правило фаервола `lan -> wan` отключите, оставив только `lan -> uniray`.
- **Весь трафик роутера тоже идёт в VPN**, включая запросы dnsmasq к публичным DNS. Серверы из `/etc/resolv.conf` шлюз исключает из туннеля только если это не `127.0.0.1`. Если у роутера dnsmasq, а VPN-сервер задан именем, а не адресом, укажите в `direct_dns` адрес DNS провайдера или используйте сервер по IP. Для адресов проверено только это.
- **Через туннель только выбранные устройства.** Список `tun_client` (адреса или IPv4-подсети) включает policy routing: через `uniray0` идут только они, а сам роутер и остальные устройства ходят как обычно. Если шлюз остановится или упадёт, их трафик пойдёт напрямую, сеть не прервётся. Устройству лучше закрепить адрес в DHCP.

  ```sh
  uci add_list uniray-gateway.main.tun_client='192.168.8.225'
  uci set uniray-gateway.main.tun='1'
  uci commit uniray-gateway && /etc/init.d/uniray-gateway restart
  ```

  Шлюз использует таблицу маршрутизации и приоритет правила `7417`, а на `uniray0` включает нестрогий `rp_filter`. Исключить устройства из туннеля (все, кроме перечисленных) по-прежнему можно только через `pbr`/`ip rule` вручную.
- Обновление: распаковать новый архив поверх, `service uniray-gateway restart`. Настройки в `/etc/config` сохраняются. Если места на флеше впритык (образ x86 даёт корневой раздел 100 МБ), распаковка поверх работающих файлов может упереться в `No space left on device`: остановите службу и удалите старые файлы (`service uniray-gateway stop; rm -rf /opt/uniray/usr`), затем распакуйте архив.
- Удаление: `service uniray-gateway stop; service uniray-gateway disable; rm -rf /opt/uniray /etc/init.d/uniray-gateway /etc/config/uniray-gateway`.
  Остаются выбор сервера, подписка и правила (`/etc/uniray-gateway`, `rm -rf /etc/uniray-gateway`, если они не нужны) и зона фаервола `uniray` с пересылкой `lan -> uniray`:
  ```sh
  uci -q delete firewall.@forwarding[-1]   # проверьте, что это именно lan -> uniray: uci show firewall | grep -B2 uniray
  uci -q delete firewall.@zone[-1]         # то же: зона uniray
  uci commit firewall; /etc/init.d/firewall restart
  ```

## Подключения и сервисы

Вкладки «Подключения» и «Сервисы» веб-интерфейса работают и здесь, подробности и базы geosite/geoip в [../README.md](../README.md#подключения-и-сервисы). Журнал подключений держится только в ОЗУ (`access_lines`, по умолчанию 1000 строк), на флеш пишутся лишь сами правила: небольшой `uniray.json` в `data_dir` при каждом изменении. Правила применяются без перезапуска Xray (кроме «Напрямую» для домена: тогда сеть прервётся на 2–3 секунды; `option hot_rules '0'` отключает применение на лету, подробности в README шлюза). Базы `geosite.dat`/`geoip.dat` (10,7 МБ) есть в архиве `-geo`: он кладёт их в `/opt/uniray/usr/share/xray`, где шлюз их ищет по умолчанию. Если `/opt/uniray` на флеше, а места мало, держите их на внешнем носителе и укажите каталог в `asset_dir`.

Если серверы провайдера не достают до российских адресов (Яндекс ТВ и т. п.), включите пресет «Локальные сети и RU напрямую»: `uci set uniray-gateway.main.ru_direct='1'; uci commit uniray-gateway; /etc/init.d/uniray-gateway restart`, либо переключателем на вкладке «Подключения» (выбор на странице сохраняется и важнее `ru_direct`). Подробности в [../README.md](../README.md#пресет-ru-напрямую).

## Не сделано

Пакета `.ipk`/`.apk` для feed OpenWrt и страницы в LuCI нет: для этого нужен рецепт (`Makefile` с SDK) и сборка Xray и Rust-шлюза под каждую цель OpenWrt.
