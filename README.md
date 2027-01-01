<img src="assets/icon.svg" width="64" height="64" alt="">

# velesdb

Сервер для приложений в одном файле: база (SQLite или Postgres), API с правилами доступа, вход, файлы, письма, события, функции на WASM, аналитика и студия.

```
velesdb init                      schema.toml, migrations/, rules/
velesdb dev                       сервер с тестовыми сервисами на http://localhost:8090/studio
velesdb migration diff first      записать миграцию из schema.toml
velesdb migration apply
velesdb migration pull            забрать в папку то, что применили в студии
velesdb migration pull --from <база>   начать schema.toml со схемы чужой базы
velesdb db copy --from <база>          перенести строки, людей и пароли из неё
velesdb gen ts --out types.ts
velesdb gen client --out client.ts
```

При первом запуске в терминале сервер печатает ссылку для создания владельца. Когда вывод уходит в журнал, ссылки там нет: владельца создаёт `velesdb owner <email>`.

## Панель

`velesdb-panel` это отдельная программа: создаёт инстансы и открывает их студию. Каждый инстанс это `compose.yaml`, который панель пишет и запускает.

```
velesdb-panel owner you@example.com                       первый владелец, пароль из stdin
velesdb-panel serve                                       http://localhost:8091/studio, Docker Compose на этой машине
velesdb-panel serve --hosts docker,prod \
  --instances 'https://{name}.apps.example.com'           ещё и кластер Uncloud из `uc ctx ls`
```

В самом кластере Uncloud панель запускает [deploy/panel.yaml](deploy/panel.yaml), её образ: `ghcr.io/alex-oleshkevich/velesdb-panel`. Нужны `docker` или `uc` в `PATH` и образ сервера: `ghcr.io/alex-oleshkevich/velesdb`, свой собирает `just image`. Файлы лежат в `panel/instances/<имя>/compose.yaml`. Их можно править: Restart применит изменения. Свои лимиты памяти, процессора и диска панель пишет рядом, в `limits.yaml`, поверх `compose.yaml`, и сам `compose.yaml` не трогает: заданное в панели главнее, 0 снимает лимит. Если инстанс с новыми лимитами не запустился, панель возвращает прежние. Число процессов и потоков каждого контейнера нового инстанса на Docker ограничено строкой `pids_limit: 1024` в `compose.yaml`; свой блок `deploy.resources.limits` должен повторить это число в `pids`, иначе Compose не примет файл и перестанут работать и Restart, и Stop, и Remove. Uncloud такого лимита не умеет. Диск ничем не ограничивается, панель только показывает превышение. Бэкап панели берёт их с собой, зашифрованными вместе со всем остальным, а восстановление кладёт на место и не заменяет уже лежащие файлы. Адрес с доменом, которого нет в DNS, панель не принимает. Новый инстанс можно создать пустым или с примером: таблица `tasks` с тремя строками, каждый пользователь читает и меняет только свои.

Бэкапы панель хранит в своей папке, `panel/backups`: копируйте их в другое место и сохраните ключ восстановления со страницы Backups. Потерянную панель поднимает `velesdb-panel restore <имя бэкапа> --from <папка с бэкапами> --data panel`, ключ из stdin. Это делают до первого `serve`: нужна пустая папка, а у панели на Postgres ещё и пустая база в `--db`. В Uncloud восстанавливайте на машине панели, пока она не развёрнута: `docker run --rm -i -v velesdb-panel-data:/data -v <папка с бэкапами>:/from:ro ghcr.io/alex-oleshkevich/velesdb-panel:<версия> restore <имя бэкапа> --from /from`. Образ берите тот же, что в `PANEL_IMAGE` (тега `latest` нет, а в 0.1.0 ещё нет `restore`), папку с бэкапами должен читать uid 65532. Затем панель запускают с теми же `--hosts`, `--instances` и `--db`; контексты `uc` в бэкап не входят. Инстансы всё это время работают, и новая панель управляет ими. После восстановления проверьте команду в инстансах: кого убрали после бэкапа, тот вернётся в панель, а незавершённое удаление людей из инстансов само не повторится.

Свой сервер Postgres добавляют один раз кнопкой Postgres server в списке инстансов: дальше панель сама заводит на нём базу и роль для каждого нового инстанса.

- [План](docs/plan.md), [все функции](docs/features.md), [сравнение с Supabase](docs/compare-supabase.md)
- [Для агентов](skill/SKILL.md)

## Установка

Сборки для Linux (x86_64, arm64) и macOS (arm64) лежат в [релизах](https://github.com/alex-oleshkevich/velesdb/releases). Проверить, что архив собран из этого репозитория:

```
gh attestation verify velesdb-*.tar.gz --repo alex-oleshkevich/velesdb
gh attestation verify oci://ghcr.io/alex-oleshkevich/velesdb:<версия> --repo alex-oleshkevich/velesdb
```

## Разработка

```
cargo test
VELESDB_TEST_PG=postgres://postgres:t@127.0.0.1:5432/postgres cargo test     то же ещё и на Postgres
node studio/icons.mjs <папка lucide-react>                                   пересобрать studio/icons.svg
```
