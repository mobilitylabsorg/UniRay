# Разработка

Нужны Rust, Go 1.27+ (движок `engine/`; `GOTOOLCHAIN=auto` скачает нужную версию сам), Node.js с pnpm и [системные зависимости Tauri](https://tauri.app/start/prerequisites/).

```sh
pnpm install
pnpm app:dev     # собирает Xray из форка, helper и движок, скачивает naive и geo-базы, запускает приложение
pnpm app:build   # релизная сборка и пакеты
```

`UNIRAY_STORE=play pnpm tauri android build --aab --target aarch64 --target armv7` собирает Android для Google Play ([README](../README.md#android)). `scripts/build-xray.sh` собирает Xray из [форка](https://github.com/mobilitylabsorg/Xray-core/tree/uniray-v26.11.9) с обработкой потерь в TUN ([performance.md](performance.md#tun-bbr)) на закреплённом коммите, `scripts/build-engine.sh` — движок. `scripts/fetch-xray.sh` скачивает geo-базы (и wintun) из релиза Xray, `scripts/fetch-naive.sh` — NaiveProxy; оба сверяют SHA-256 (при обновлении версии меняйте её вместе с хэшами).

<details>
<summary><b>Тесты</b></summary>

```sh
cargo test
```

Часть тестов прогоняет сгенерированные конфиги через настоящий Xray, включая передачу трафика по loopback. Они включаются переменными окружения, без них пропускаются:

```sh
UNIRAY_XRAY_BIN=$PWD/src-tauri/binaries/uniray-xray-$(rustc -vV | sed -n 's/^host: //p') \
XRAY_LOCATION_ASSET=$PWD/src-tauri/resources cargo test
```

Движок проверяется против настоящего сервера amneziawg-go в network namespaces (нужен root): `sudo bash engine/e2e/run.sh`.

</details>

<details>
<summary><b>Клиенты корпоративных сетей</b></summary>

`uniray-ovpn` (ядро OpenVPN 3, `ovpn/`) и `uniray-cp` (snx-rs с патчами из `cp/`) собирает `scripts/prepare-sidecars.sh` через `scripts/build-ovpn.sh` и `scripts/build-cp.sh`: Linux и Windows — в Docker без сети (статические бинарники), Android — тоже в Docker с NDK из `NDK_HOME`, macOS — на Mac (`brew install asio`). На Linux оба собираются статическими без PIE: linuxdeploy прописывает RPATH всем исполняемым файлам AppImage, и static-pie от этого падает при запуске.

Если у Docker выбран сборщик buildx с драйвером docker-container, сборка образов может зависнуть: запускайте с `BUILDX_BUILDER=default`.

</details>

<details>
<summary><b>OpenVPN: сертификат на аппаратном ключе</b></summary>

`uniray-ovpn` собран с External PKI ядра OpenVPN 3 (провайдер `xkey`, `ENABLE_EXTERNAL_PKI`) и с флагом `--external-pki` спрашивает сертификат и подписи у движка по своим stdout/stdin: `pki-cert` → `pki-cert <DER в base64> [<DER CA> …]` (сертификат и цепочка к нему), `pki-sign <алгоритм> <hashalg|-> <saltlen|-> <данные в base64>` → `pki-sig <base64>`, на ошибку — `pki-error <текст>`. С `hashalg` ядро передаёт само сообщение (DigestSign), хеш считает движок; подпись ECDSA — в DER. Статический `uniray-ovpn` (на Linux — musl) не может загрузить системные библиотеки, поэтому с брелоком работает движок (`engine/pki*.go`): на Linux — свой клиент протокола pcscd (`engine/pcsclite.go`) и команды PIV (`engine/piv.go`), на macOS — Security.framework через cgo, на Windows — CNG. PIN приходит в конфиге движка (как пароль, файл 600, движок удаляет его после чтения) и живёт только в памяти; «touch» / «touched» в журнале движка — касание.

Где живёт PIN: в приложении — `src-tauri/src/pins.rs` (память процесса, по id сети), спрашивается один раз при подключении сети и отдаётся каждому новому запуску ядра (`prepare_corps`, `corp_reconnect`): приложение перезапускает весь прогон — Xray, движок, `uniray-ovpn` — когда сервер прислал новые сети («the server pushed other networks», `corp::on_log`), при смене сервера и настроек. Забывается, когда сеть уходит из соединения (`start` оставляет PIN только сетей нового прогона), при отключении, при неудачном старте и конце прогона, и по строке движка `corp[<id>]: pin forgotten`. В движке PIN держит `hardwareKey` на все сессии прогона (свои переподключения и пересогласования); забывает и пишет «pin forgotten», когда ключ отверг PIN, когда ключа нет (`keyGone`: pcscd не видит карту, на карте нет PIV-сертификата, на macOS/Windows нет сертификата токена) и когда сертификат на ключе стал другим (другой ключ). Перезапуск ради новых маршрутов ждёт, пока все сети прогона закончат подключаться (до 45 с), чтобы был один перезапуск, а не по одному на каждую сеть (и касанию). Применять маршруты без перезапуска нельзя без изменения маршрутизации и DNS Xray на лету (API Xray) и маршрутов TUN в helper — пока не сделано.

Без сертификата: профиль без `cert`/`pkcs12` и без аппаратного ключа идёт без клиентского сертификата (`setenv CLIENT_CERT 0`), его `extra-certs` движок вырезает (`withoutExtraCerts`). Сервер, которому нужен сертификат, молча бросает такую сессию, а ядро ждёт или повторяет без событий; `uniray-ovpn` замечает, что после «VERIFY OK: depth=0» сервера за 20 с не было ни «SSL Handshake», ни события (или пришло RECONNECTING/DISCONNECTED), пишет движку `hint <почему>` и заканчивает сессию; движок сообщает это причиной `down`, окно — «сервер, похоже, требует клиентский сертификат».

Цепочка: серверу может быть известен только корень, тогда клиент должен прислать промежуточный CA (у админских брелоков ZeBrains — `zb-admin-dev-ca`) в TLS Certificate после своего сертификата. Ядро берёт её из `ExternalPKICertRequest::supportingChain` и кладёт в опцию `extra-certs` (`process_epki_cert_chain` в `client/ovpncli.cpp`), если в профиле своей `extra-certs` нет; OpenSSL отправляет её через `SSL_CTX_add_extra_chain_cert`. Без `extra-certs` OpenSSL сам строит цепочку из CA в `<ca>` профиля, а с ней — нет. Отсюда порядок в `hardwareKey.supportingChain` (`engine/pki.go`): 1) `<extra-certs>` / `extra-certs` профиля — движок цепочку не даёт, ядро отправит профильную; 2) цепочка до самоподписанного корня собирается из `<ca>` — тоже не даёт, OpenSSL отправит её сам; 3) иначе — CA рядом с ключом (`caStore`): на Linux — сертификаты CA в остальных слотах PIV (9c, 9d, 9e, 82–95; только GET DATA, без PIN и касания), на macOS — цепочка `SecTrust` из связок ключей (без сети) и сертификаты токенов, на Windows — `CertGetCertificateChain` (без AIA и сети); тогда движок отдаёт всю цепочку без корня, включая часть из `<ca>`, потому что `extra-certs` выключает сборку OpenSSL. Результат кэшируется на сертификат. Без `<ca>` цепочка не отдаётся — ядро приняло бы её за CA сервера. AIA не используется: при входе в VPN сети ещё нет.

Проверка:

```sh
(cd engine && go test ./...)          # PIV на модели карты, протокол pcscd на модели pcscd, pki-* по трубам, DER, PKCS #1, PSS, сборка цепочки
# Настоящее ядро и сервер OpenVPN 2 с программной заменой брелока (без root, в своих namespace):
bash scripts/build-ovpn.sh x86_64-unknown-linux-gnu /tmp/uniray-ovpn
(cd engine && go test -c -o /tmp/engine.test . && UNIRAY_OVPN_BIN=/tmp/uniray-ovpn unshare -rn sh -c \
  'ip link set lo up && /tmp/engine.test -test.run OVPNExternalPKI -test.v')
#   OVPNExternalPKIChain: сервер доверяет только корню; цепочка из <extra-certs>, из <ca>, с ключа — проходит
#   (сервер пишет «VERIFY OK: depth=1» для промежуточного), без цепочки — «unable to get local issuer certificate»
# С настоящим брелоком: тестовый сервер, движок спрашивает PIN, notify-send перед каждым касанием
bash engine/e2e/ovpn_hardware_key.sh                # движок сам; сервер знает только корень, промежуточный — в <extra-certs> профиля
bash engine/e2e/ovpn_hardware_key.sh --chain key    # промежуточного нет в профиле: движок ищет его на ключе
bash engine/e2e/ovpn_hardware_key.sh --chain server # как раньше: промежуточный у сервера
bash engine/e2e/ovpn_hardware_key.sh --app          # сервер на 127.0.0.1 и профили для приложения в build/hwkey/ (с --chain тоже)
```

На админском брелоке ZeBrains промежуточного CA нет (`zb-piv-admin.py install` пишет только сертификат в 9a), поэтому `--chain key` с ним — отрицательная проверка: сервер отказывает без цепочки. Журнал приложения на десктопе пишется и в файл: `<папка данных>/logs/uniray.log` (Linux: `~/.local/share/dev.uniray.app/logs/`), при 4 МБ уходит в `uniray.log.1` (`src-tauri/src/logfile.rs`). Строк доступа и строк Xray об отдельных соединениях (`[<id>] …`) и строк только со sniffed-доменом в файле нет.

Без брелока сценарий можно прогнать с моделью pcscd: см. `TestServeFakePCSCD` в `engine/pcsclite_test.go` (`UNIRAY_FAKE_PCSCD_CA_ON_KEY=1` кладёт промежуточный в слот 82). Код для macOS (`engine/pki_darwin.go`, cgo) собирается только на Mac.

</details>

<details>
<summary><b>Windows: кросс-сборка с Linux</b></summary>

Нужны `cargo-xwin` (`cargo install cargo-xwin`; при первой сборке скачивает Windows SDK и CRT от Microsoft), `rustup target add x86_64-pc-windows-msvc` и `makensis` для установщика.

```sh
bash scripts/prepare-sidecars.sh --release x86_64-pc-windows-msvc
pnpm tauri build --runner cargo-xwin --target x86_64-pc-windows-msvc --bundles nsis
```

Установщик появится в `target/x86_64-pc-windows-msvc/release/bundle/nsis/`. Для портативной версии достаточно содержимого `target/x86_64-pc-windows-msvc/release/`: `uniray.exe`, `uniray-xray.exe`, `uniray-helper.exe`, `uniray-engine.exe`, `uniray-naive.exe`, `uniray-ovpn.exe`, `uniray-cp.exe`, `wintun.dll` и папка `resources`.

Скрипт установщика Tauri подключает `Win\RestartManager.nsh` из NSIS 3.09+. С более старым NSIS (например, 3.08 из Ubuntu 22.04) скопируйте `scripts/nsis/Win` в его папку `Include`.

</details>

<details>
<summary><b>CI и подпись</b></summary>

`.github/workflows/build.yml` собирает все пакеты на каждый push в `main`, на pull request и вручную; при push тега `v*` они же публикуются как релиз. Тег с суффиксом (`v0.5.0-rc.1`) публикуется с меткой «пререлиз»: с заметками своей версии из `CHANGELOG.md`, без `latest.json`, и «последним» релизом не становится — автообновление его не предлагает. Всё собирается на раннерах GitHub (для публичного репозитория они бесплатны): Linux и Windows (кросс-сборкой) на Ubuntu 22.04, Android и шлюз (MikroTik, LXC, OpenWrt) на свежей Ubuntu, macOS на `macos-latest`. Своего раннера нет намеренно: в публичном репозитории pull request из форка выполнил бы на нём свой код.

**Android.** Без секретов APK подписывается одноразовым отладочным ключом, и каждая сборка ставится только начисто. Чтобы обновления ставились поверх, добавьте в секреты репозитория `ANDROID_KEYSTORE` (keystore в base64), `ANDROID_KEYSTORE_PASSWORD` и `ANDROID_KEY_ALIAS`.

**macOS.** Без секретов приложение подписывается ad-hoc. Для подписи и нотаризации добавьте `APPLE_CERTIFICATE` (Developer ID Application в .p12, base64), `APPLE_CERTIFICATE_PASSWORD`, `APPLE_SIGNING_IDENTITY`, `APPLE_ID`, `APPLE_PASSWORD` (пароль приложения с appleid.apple.com) и `APPLE_TEAM_ID`. Нужен платный Apple Developer Program.

**Пароль helper.** TUN на macOS запускает `uniray-helper` из root-owned копии в `/Library/Application Support/UniRay`, поставленной один раз. Дальше daemon проверяет клиента:

- сборка в `/Applications` — по хешу кода, поэтому после каждой пересборки нужен новый пароль (так у обычных пользователей: обновление приложения = одно подтверждение);
- сборка в другом каталоге (например, `target/release/bundle/macos`) — по пути бандла приложения, чтобы пересборка GUI не спрашивала пароль. Перенос приложения в другой каталог — одно подтверждение.

Привилегированная часть (helper, Xray, движки, geo-базы) сравнивается по SHA-256: если она изменилась, приложение ставит новую копию и просит пароль — так на стенде не остаются старые движки.

</details>

<details id="ios">
<summary><b>iOS</b></summary>

В CI iOS не собрать: нужны Mac с Xcode и аккаунт Apple. Сейчас приложение на iOS запускается, импортирует серверы и обновляет подписки, но **не подключается**: для VPN на iOS нужно расширение Network Extension (Packet Tunnel) с ядром Xray внутри, а его ещё нет. Для такого расширения обязателен платный Apple Developer Program ($99 в год).

Сборка на Mac:

1. Установите Xcode из App Store, запустите его один раз и примите лицензию. Затем:
   ```sh
   xcode-select --install
   brew install cocoapods
   rustup target add aarch64-apple-ios aarch64-apple-ios-sim
   ```
2. В корне репозитория:
   ```sh
   pnpm install
   pnpm tauri ios init        # создаёт Xcode-проект в src-tauri/gen/apple
   ```
3. Укажите Team ID (Xcode → Settings → Accounts или developer.apple.com → Membership): в `src-tauri/tauri.ios.conf.json` как `"bundle": { "iOS": { "developmentTeam": "ABCDE12345" } }` или переменной `APPLE_DEVELOPMENT_TEAM`.
4. Запуск:
   ```sh
   pnpm tauri ios dev                       # в симуляторе
   pnpm tauri ios dev --host                # на iPhone по кабелю («Режим разработчика» на телефоне)
   pnpm tauri ios build --export-method debugging   # .ipa в src-tauri/gen/apple/build/arm64/
   ```
   Готовый `.ipa` ставится на iPhone через Xcode (Window → Devices and Simulators).

</details>
