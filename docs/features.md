# Полный набор функций

Число: этап, на котором функция появляется, этапы описаны в [plan.md](plan.md). Ссылка открывает экран [прототипа](design/studio.html), где функция нарисована. «—»: экран не нужен, это API, CLI или устройство сервера. `node docs/design/studio/check.mjs` падает, если ссылка ведёт в никуда или экран здесь не упомянут.

## Данные и API

| Функция | Этап | Экран |
|---|---|---|
| Таблицы, представления, связи, индексы, уникальность, значения по умолчанию | 1 | [tables](design/studio.html#tables), [fields](design/studio.html#fields), [newtable](design/studio.html#newtable) |
| Поля: текст, целое, дробное, decimal, да/нет, дата, время, выбор (один или несколько), JSON, связь, email, URL, автодата, UUIDv7 | 1 | [field](design/studio.html#field) |
| Поля файл и форматированный текст 2, вычисляемое 3, вектор 4 | 2–4 | [field](design/studio.html#field) |
| Проверки поля: обязательность, уникальность, пределы, шаблон, своё выражение | 1 | [field](design/studio.html#field) |
| Чтение, создание, правка, upsert, удаление | 1 | [record](design/studio.html#record), [newrecord](design/studio.html#newrecord), [api](design/studio.html#api) |
| Массовая правка и удаление по списку или фильтру | 1 | [selected](design/studio.html#selected) |
| Фильтры: сравнение, `in`, поиск по строке, `null`, даты, JSON, связи, гео; группы И/ИЛИ | 1 | [filter](design/studio.html#filter), [api](design/studio.html#api) |
| Сортировка: несколько полей, по связи, по расстоянию, место `null` | 1 | [records](design/studio.html#records), [api](design/studio.html#api) |
| Страницы: курсор (по умолчанию), номер страницы, offset | 1 | [api](design/studio.html#api) |
| Подсчёт: нет, точный, приблизительный | 1 | [api](design/studio.html#api) |
| Выбор полей и вложенных связей, лимит глубины и стоимости запроса | 1 | [related](design/studio.html#related), [api](design/studio.html#api) |
| Пакет операций одной транзакцией, ключ идемпотентности, защита от перезаписи чужой правки | 1 | [api](design/studio.html#api) |
| Группировка: count, sum, avg, min, max, по дню и по полю | 2 | [api](design/studio.html#api), [chart](design/studio.html#chart) |
| Полнотекстовый поиск (FTS5 и `tsvector`) | 2 | [search](design/studio.html#search), [records](design/studio.html#records) |
| Сохранённые запросы как эндпоинты: параметры с типами, правило вызова, кеш ответа | 2 | [query](design/studio.html#query) |
| Чистый SQL с правами администратора, только для тех, кому видны личные данные; план запроса, история, график из ответа | 1 | [sql](design/studio.html#sql), [team](design/studio.html#team) |
| OpenAPI и готовый код с текущим фильтром | 1 | [api](design/studio.html#api) |
| Импорт CSV, JSON, GeoJSON, Excel: сопоставление колонок, пропуск ошибок, upsert | 2 | [import](design/studio.html#import) |
| Экспорт CSV, JSON, GeoJSON | 1 | [records](design/studio.html#records) |
| Мягкое удаление, корзина, срок хранения | 3 | [options](design/studio.html#options) |
| История записи: кто, что, когда, возврат версии | 3 | [history](design/studio.html#history), [options](design/studio.html#options) |
| Автоудаление старых строк по условию | 3 | [options](design/studio.html#options) |
| Подключение к готовой базе Postgres: таблицы видны, но закрыты | 3 | [connect](design/studio.html#connect) |
| Поиск по таблицам и закреплённые таблицы | 1 | [tables](design/studio.html#tables) |

## Гео

| Функция | Этап | Экран |
|---|---|---|
| Точка, радиус, рамка, ближайшие, расстояние, «внутри полигона из запроса» | 1 | [filter](design/studio.html#filter), [api](design/studio.html#api) |
| Линия и полигон как поля, пересечение, площадь, длина, GeoJSON | 2 | [field](design/studio.html#field) |
| Карта в таблице: точки, кластеры, фильтр рамкой карты | 1 | [map](design/studio.html#map) |
| Группировка по ячейкам H3 | 3 | [api](design/studio.html#api) |
| Геозоны: событие, когда точка вошла в область или вышла | 3 | [options](design/studio.html#options), [live](design/studio.html#live) |
| Перепроецирование, топология, растры: только PostGIS | 2 | — |

## Схема и наборы изменений

| Функция | Этап | Экран |
|---|---|---|
| Набор изменений: автор, список правок, что выполнится, прошли ли тесты, кто потеряет доступ | 1 | [changes](design/studio.html#changes), [changeset](design/studio.html#changeset) |
| Набор с копией данных и своим адресом: доля строк, личное скрыто, сам удаляется | 4 | [changes](design/studio.html#changes) |
| Применение одного набора пишет миграцию; отмена миграции | 1 | [applied](design/studio.html#applied), [confirm](design/studio.html#confirm) |
| Конфликт двух наборов: выбор стороны и сравнение доступа | 2 | [merge](design/studio.html#merge) |
| В наборе едут вместе: схема, правила, функции, шаблоны, промпты, флаги | 2 | [changeset](design/studio.html#changeset) |
| Кто-то поправил базу напрямую: записать как миграцию или вернуть | 2 | [changes](design/studio.html#changes) |
| Замер на копии: сколько будут ждать записи | 2 | [changeset](design/studio.html#changeset) |
| Миграции файлами TOML, одни на обе базы, плюс шаг с чистым SQL для каждой базы | 1 | [applied](design/studio.html#applied), [migration](design/studio.html#migration) |
| Снимок схемы `schema.toml` в репозитории; `diff` сам пишет миграцию по разнице | 1 | [migration](design/studio.html#migration), [cli](design/studio.html#cli) |
| Проверка миграции на копии данных до применения, после применения сверка со снимком | 1 | [migration](design/studio.html#migration) |
| Отмена миграции с предупреждением, какие данные не вернуть; бэкап перед применением | 1 | [migration](design/studio.html#migration), [confirm](design/studio.html#confirm) |
| Где какая миграция применена: main, копии, тестовый сервер | 2 | [migration](design/studio.html#migration) |
| Снять схему с готовой базы (`migration pull`) | 3 | [connect](design/studio.html#connect) |
| Схема на main меняется только через набор | 2 | [project](design/studio.html#project) |
| Схема на картинке | 2 | [diagram](design/studio.html#diagram) |
| Перенос проекта из SQLite в Postgres одной командой | 5 | [progress](design/studio.html#progress) |
| Перенос из PocketBase и Supabase вместе с паролями | 5 | [newinstance](design/studio.html#newinstance), [signin](design/studio.html#signin) |

## Доступ

| Функция | Этап | Экран |
|---|---|---|
| Правила на чтение, создание, правку, удаление; `record` (было) и `next` (стало); всё закрыто с начала | 1 | [access](design/studio.html#access) |
| RLS в Postgres: правила становятся настоящими политиками базы, сервер не может их обойти | 1 | [rls](design/studio.html#rls) |
| RLS в SQLite нет: те же правила сервер добавляет в каждый запрос, общий набор тестов сверяет ответы двух баз | 1 | [rls](design/studio.html#rls), [access](design/studio.html#access) |
| Скрытые поля закрыты и в самой базе через права на столбцы | 1 | [rls](design/studio.html#rls) |
| Представления подчиняются правам читающего | 1 | [rls](design/studio.html#rls) |
| Поиск и карта остаются быстрыми под RLS: сначала индекс, потом политики | 1 | [rls](design/studio.html#rls) |
| Прямое подключение к Postgres под логином человека или роли, политики действуют (BI, Metabase) | 3 | [rls](design/studio.html#rls) |
| Свои политики Postgres шагом миграции | 3 | [rls](design/studio.html#rls) |
| Тесты правил файлами: кто, что, можно или нельзя; `rules explain` говорит, какая строка правила отказала | 1 | [access](design/studio.html#access), [rls](design/studio.html#rls) |
| Права на поля: скрытые нельзя прочитать, отфильтровать, отсортировать, найти поиском | 1 | [access](design/studio.html#access), [field](design/studio.html#field) |
| Личные поля: без права видно «Скрыто» в записях, истории, экспорте, событиях и ответах AI | 2 | [field](design/studio.html#field), [team](design/studio.html#team) |
| Таблица «кто что может»: роли, аноним, конкретный человек | 1 | [access](design/studio.html#access) |
| Кто потеряет или получит доступ после правки | 2 | [access](design/studio.html#access), [changeset](design/studio.html#changeset) |
| Открыть всем можно только с письменной причиной | 1 | [opentable](design/studio.html#opentable) |
| Срочно закрыть доступ одной кнопкой, без набора изменений | 2 | [overview](design/studio.html#overview), [closed](design/studio.html#closed) |
| Проверка анонимом на чтение и запись | 2 | [access](design/studio.html#access), [advisor](design/studio.html#advisor) |
| Смотреть данные глазами роли или человека | 2 | [records](design/studio.html#records), [live](design/studio.html#live) |
| Роли и права: `auth.can("visits:assign")` | 2 | [roles](design/studio.html#roles), [newrole](design/studio.html#newrole) |
| Ключи API: область, срок, адреса, отзыв; хранится только хеш, показывается один раз | 1 | [keys](design/studio.html#keys), [keynew](design/studio.html#keynew), [key](design/studio.html#key), [keyview](design/studio.html#keyview) |
| Лимиты запросов по адресу, человеку, ключу и таблице | 2 | [access](design/studio.html#access), [project](design/studio.html#project) |
| Лимит строк в ответе и размера запроса | 1 | [access](design/studio.html#access), [project](design/studio.html#project) |

## Вход и люди

| Функция | Этап | Экран |
|---|---|---|
| Email и пароль, имя и пароль, подтверждение, сброс | 1 | [signin](design/studio.html#signin) |
| Ссылка и код на почту | 2 | [signin](design/studio.html#signin) |
| Google, Apple, GitHub и любой OIDC | 2 | [signin](design/studio.html#signin) |
| Microsoft, Facebook, Discord, Telegram | 3 | [signin](design/studio.html#signin) |
| Пасскеи: вход, несколько ключей, имя, отзыв, несколько доменов | 2 | [signin](design/studio.html#signin), [person](design/studio.html#person) |
| MFA: пасскей, TOTP, резервные коды; обязательна для роли; доверенное устройство | 2 | [protection](design/studio.html#protection) |
| Sudo: уровень и давность подтверждения, в правилах и в студии | 2 | [protection](design/studio.html#protection), [confirm](design/studio.html#confirm) |
| Clerk или любой OIDC вместо своего входа, проверка токена, связывание людей по почте | 2 | [provider](design/studio.html#provider) |
| Гости с превращением в аккаунт | 3 | [signin](design/studio.html#signin) |
| SMS через абстрактного провайдера | 3 | [signin](design/studio.html#signin), [senders](design/studio.html#senders) |
| Сессии: устройства, выход везде, смена refresh-токена, поиск кражи, пределы | 2 | [person](design/studio.html#person), [protection](design/studio.html#protection) |
| Блокировка, выгрузка и удаление человека | 2 | [person](design/studio.html#person) |
| Вход от имени пользователя: причина, срок, полоса сверху, аудит | 3 | [asuser](design/studio.html#asuser) |
| Защита от перебора, утёкшие пароли, одноразовая почта | 2 | [protection](design/studio.html#protection) |
| Капча | 3 | [protection](design/studio.html#protection) |
| Кто может вступить: все, по приглашению, домены почты, проверка функцией | 2 | [signin](design/studio.html#signin) |
| Готовые страницы входа: логотип, цвет, порядок, тексты, языки, тёмная тема; компоненты React | 2 | [screens](design/studio.html#screens) |
| Свои поля у пользователя; поле, на которое смотрят правила, сам человек менять не может | 1 | [people](design/studio.html#people), [person](design/studio.html#person) |
| Импорт и экспорт людей с хешами паролей | 3 | [people](design/studio.html#people), [signin](design/studio.html#signin) |
| Свой сервер OAuth 2.1/OIDC для других приложений | 4 | [signin](design/studio.html#signin) |
| SAML и SCIM | 5 | [provider](design/studio.html#provider) |

## Файлы

| Функция | Этап | Экран |
|---|---|---|
| Хранилища: локальный диск, любой S3, GCS, Azure | 2 | [bucket](design/studio.html#bucket) |
| Правила тем же языком | 2 | [bucket](design/studio.html#bucket) |
| Прямая загрузка, подписанные ссылки со сроком | 2 | [file](design/studio.html#file), [files](design/studio.html#files) |
| Лимиты размера и типа, тип проверяется по содержимому, место и камера удаляются | 2 | [bucket](design/studio.html#bucket) |
| Лимит места на человека | 3 | [bucket](design/studio.html#bucket) |
| Картинки: размер, обрезка, формат, кеш; разбор в отдельном процессе с лимитом памяти | 3 | [file](design/studio.html#file), [bucket](design/studio.html#bucket) |
| Докачка больших файлов (TUS) | 3 | [bucket](design/studio.html#bucket) |
| Доступ по протоколу S3 и ключи S3 | 3 | [bucket](design/studio.html#bucket), [keys](design/studio.html#keys) |
| Переезд файлов в другое хранилище без остановки | 3 | [bucket](design/studio.html#bucket), [progress](design/studio.html#progress) |
| Версии и возврат | 3 | [file](design/studio.html#file) |
| Проверка вирусов через расширение | 5 | [bucket](design/studio.html#bucket) |

## Почта и push

| Функция | Этап | Экран |
|---|---|---|
| Провайдеры: SMTP, Resend, Postmark, SES, вебхук; запасной провайдер | 2 | [senders](design/studio.html#senders) |
| Локальный ящик для разработки: письма никуда не уходят | 1 | [senders](design/studio.html#senders), [sent](design/studio.html#sent) |
| Шаблоны MJML и HTML, блоки, общий макет, языки, версии | 2 | [mail](design/studio.html#mail), [template](design/studio.html#template) |
| Параметры с типами: ошибка видна до отправки | 2 | [template](design/studio.html#template) |
| Просмотр на телефоне и десктопе, тест себе | 2 | [template](design/studio.html#template) |
| API отправки, очередь, повторы, отложенная отправка | 2 | [sent](design/studio.html#sent), [letter](design/studio.html#letter) |
| SPF, DKIM, DMARC: записи и проверка | 2 | [senders](design/studio.html#senders) |
| Доставка, отказы, жалобы, список заблокированных адресов | 3 | [letter](design/studio.html#letter), [blocked](design/studio.html#blocked) |
| Открытия и клики, выключены с начала | 3 | [senders](design/studio.html#senders) |
| Ответы на письма в функцию | 4 | [senders](design/studio.html#senders) |
| Push в браузер и на установленный сайт | 3 | [senders](design/studio.html#senders) |
| Push на iPhone и Android | 5 | [senders](design/studio.html#senders) |

## События

| Функция | Этап | Экран |
|---|---|---|
| Подписка на запись и таблицу по SSE, права проверяет база | 2 | [live](design/studio.html#live), [api](design/studio.html#api) |
| Подписка на фильтр, WebSocket, продолжение с места обрыва | 3 | [live](design/studio.html#live) |
| Каналы: сообщения и кто в сети, правило у канала | 3 | [live](design/studio.html#live) |
| Просмотр вживую: что ушло, кому, от кого скрыто; отправка тестового события | 3 | [live](design/studio.html#live) |
| Несколько узлов на Postgres | 5 | [server](design/studio.html#server) |

## Функции и автоматика

| Функция | Этап | Экран |
|---|---|---|
| Очередь: повторы, приоритет, отсрочка, упавшие | 2 | [jobs](design/studio.html#jobs), [job](design/studio.html#job) |
| Исходящие вебхуки: подпись, доставки, повтор, смена секрета | 2 | [webhooks](design/studio.html#webhooks), [webhook](design/studio.html#webhook) |
| Входящие вебхуки | 3 | [webhook](design/studio.html#webhook) |
| Секреты | 2 | [secrets](design/studio.html#secrets), [newsecret](design/studio.html#newsecret) |
| Скрипты JS и TS прямо в студии, без сборки | 3 | [functions](design/studio.html#functions), [function](design/studio.html#function) |
| Пакеты npm: собирает CLI у разработчика, на сервер уходит готовый файл | 3 | — |
| Проверка типов по схеме: видно, какой скрипт сломает удалённое поле | 3 | [function](design/studio.html#function), [changeset](design/studio.html#changeset) |
| Когда запускать: до и после записи, входа, загрузки, письма; HTTP; очередь; расписание | 3 | [fnset](design/studio.html#fnset) |
| Расписание | 3 | [schedule](design/studio.html#schedule), [newschedule](design/studio.html#newschedule) |
| Компоненты WASM на Rust, Go, Python, JS | 3 | [components](design/studio.html#components), [component](design/studio.html#component) |
| Разрешения: таблицы, хосты, секреты, локальные адреса закрыты; лимиты времени, памяти, одновременных запусков | 3 | [fnset](design/studio.html#fnset), [component](design/studio.html#component) |
| Версии, откат, журнал и трассировка вызова | 3 | [runs](design/studio.html#runs), [function](design/studio.html#function) |
| Флаги: имя, правило, значение, кому достанется | 4 | [flags](design/studio.html#flags), [flag](design/studio.html#flag) |
| Свои провайдеры почты, SMS, файлов и AI через WASM | 4 | [component](design/studio.html#component) |
| Свои страницы и поля в студии | 5 | — |
| Каталог расширений | после 1.0 | — |

## Аналитика

| Функция | Этап | Экран |
|---|---|---|
| Расход: запросы, задержка, ошибки, строки, трафик по эндпоинтам, ключам, людям, функциям | 3 | [usage](design/studio.html#usage) |
| Посещения без cookie: страницы, источники, страны, устройства, кампании, доля отказов | 3 | [traffic](design/studio.html#traffic) |
| Скорость и ошибки у посетителей: LCP, INP, CLS | 3 | [traffic](design/studio.html#traffic) |
| Кто сейчас на сайте | 3 | [traffic](design/studio.html#traffic) |
| События: с сайта, из приложения и сами из базы («`visits.status` стал `done`») | 3 | [events](design/studio.html#events), [event](design/studio.html#event), [tracking](design/studio.html#tracking) |
| Описание события: поля, типы, личные данные; незнакомое видно сразу | 3 | [event](design/studio.html#event), [tracking](design/studio.html#tracking) |
| Графики из таблиц, событий и SQL: столбцы, линии, число, таблица, карта, сравнение с прошлым, цель | 3 | [chart](design/studio.html#chart) |
| Доски: график из любого экрана, общий фильтр, письмо по расписанию, рассказ AI | 3 | [boards](design/studio.html#boards), [board](design/studio.html#board) |
| Воронки: шаги, срок, разбивка, кто отвалился | 4 | [funnel](design/studio.html#funnel) |
| Возвраты по неделям и месяцам | 4 | [retention](design/studio.html#retention) |
| Группы людей: вручную, по таблицам, по событиям; применение в письмах и флагах | 4 | [groups](design/studio.html#groups), [group](design/studio.html#group) |
| Согласие на постоянный идентификатор, «не отслеживать», исключить свою команду | 3 | [tracking](design/studio.html#tracking) |
| Работа через свой домен | 3 | [tracking](design/studio.html#tracking) |
| Хранение: сырые события 90 дней, итоги по дням 5 лет; удаление человека; выгрузка Parquet в S3 | 3 | [tracking](design/studio.html#tracking) |
| Графики в вашем приложении: React, веб-компонент, данные, картинка; каждый видит своё | 5 | [embed](design/studio.html#embed) |

## AI

| Функция | Этап | Экран |
|---|---|---|
| Доступ агентов по сети: кто подключён, срок, отзыв | 4 | [agents](design/studio.html#agents) |
| MCP для пользователей приложения: их данные по их правам, вход через OAuth | 4 | [agents](design/studio.html#agents) |
| Доступ агента: узкий, короткий, каждое действие с причиной в журнале | 4 | [agent](design/studio.html#agent) |
| Агент меняет схему только в наборе изменений, применяет человек | 1 | [agent](design/studio.html#agent), [changeset](design/studio.html#changeset) |
| Помощник с правами спросившего: вопрос к данным, график, SQL, схема, правило, скрипт, объяснение ошибки | 4 | [assistant](design/studio.html#assistant) |
| Эмбеддинги включаются у поля и обновляются сами | 4 | [vectors](design/studio.html#vectors) |
| Поиск: по смыслу, по словам, вместе; пересортировка моделью; по правам | 4 | [vectors](design/studio.html#vectors) |
| Шлюз к моделям: ключи на сервере, лимит **в деньгах** на проект, агента, человека; запасная модель; кеш | 4 | [models](design/studio.html#models) |
| Провайдеры: Anthropic, OpenAI, Google, Voyage, совместимые, локальные | 4 | [models](design/studio.html#models) |
| Промпты: версии, проверка на своих данных, сравнение, цена | 4 | [prompts](design/studio.html#prompts) |
| AI-поля: сводка, категория, перевод, извлечение из файла | 5 | [field](design/studio.html#field) |

## Эксплуатация

| Функция | Этап | Экран |
|---|---|---|
| Один файл, образ Docker, первый запуск в браузере | 1 | [setup](design/studio.html#setup) |
| Свои домены для API и студии, сертификаты Let's Encrypt | 2 | [project](design/studio.html#project) |
| Журнал запросов: фильтр, время по шагам, та же ошибка у других; тела не хранятся, включаются на час | 1 | [requests](design/studio.html#requests), [request](design/studio.html#request) |
| Аудит: кто, что, с чем, почему, откуда | 1 | [audit](design/studio.html#audit) |
| Ход и сбой долгих работ | 2 | [progress](design/studio.html#progress) |
| Советник: открытый доступ, медленные запросы, нехватка индексов; у каждой находки готовая правка | 2 | [advisor](design/studio.html#advisor), [advice](design/studio.html#advice) |
| Оповещения: условие, кому, куда (push, почта, Telegram, адрес) | 2 | [alerts](design/studio.html#alerts), [newalert](design/studio.html#newalert) |
| OpenTelemetry, Prometheus, журнал в S3 | 3 | [server](design/studio.html#server) |
| Самообновление и возврат на прежнюю версию | 3 | [server](design/studio.html#server) |
| Обновление без потери запросов: копия, проверка, передача соединений, сам возвращается при сбое | 3 | [server](design/studio.html#server) |
| Только чтение и режим «закрыто на работы» | 2 | [project](design/studio.html#project) |
| Настройки файлом: взять с сервера, положить на сервер | 2 | [cli](design/studio.html#cli) |
| Выгрузить всё: данные, файлы, людей, правила | 2 | [project](design/studio.html#project) |
| Удаление проекта с подтверждением | 1 | [delete](design/studio.html#delete) |

## Бэкапы

| Функция | Этап | Экран |
|---|---|---|
| Бэкап вручную и командой, на диск или в любой S3: Amazon, Cloudflare R2, Backblaze B2, MinIO, Hetzner, свой адрес | 1 | [backups](design/studio.html#backups), [backupto](design/studio.html#backupto) |
| Шифрование на сервере до отправки, ключ восстановления только у владельца | 1 | [backupto](design/studio.html#backupto), [recovery](design/studio.html#recovery) |
| Проверка хранилища: пишет, читает, грузит частями, не перезаписывает, ключ не может удалять | 1 | [backupto](design/studio.html#backupto) |
| Один формат для обеих баз, `pg_dump` не нужен | 1 | — |
| По расписанию, срок хранения, файлы вместе с данными | 2 | [backups](design/studio.html#backups) |
| Пробное восстановление раз в неделю и сверка | 2 | [backups](design/studio.html#backups) |
| Второе место для копии | 2 | [backupto](design/studio.html#backupto) |
| Восстановление в новый набор изменений, не поверх main | 2 | [backups](design/studio.html#backups) |
| Восстановление на любой момент, SQLite: журнал идёт в S3 непрерывно | 3 | [backups](design/studio.html#backups), [progress](design/studio.html#progress) |
| Восстановление на любой момент, свой Postgres; облачный делает это сам | 5 | [backups](design/studio.html#backups) |

## Студия

| Функция | Этап | Экран |
|---|---|---|
| Вход по пасскею или паролю с кодом, команда, роли в студии, MFA для всех, свои адреса | 1–2 | [login](design/studio.html#login), [team](design/studio.html#team), [account](design/studio.html#account) |
| Главная: что требует внимания, запросы, ошибки, последние действия | 1 | [overview](design/studio.html#overview) |
| Поиск ⌘K: таблицы, люди, записи, настройки, действия | 1 | [search](design/studio.html#search) |
| Запись панелью справа или на весь экран: поля, связи, история, JSON | 1 | [record](design/studio.html#record), [related](design/studio.html#related), [history](design/studio.html#history), [json](design/studio.html#json) |
| Пустые экраны, загрузка, ошибка, нет прав, нет связи | 1 | [empty](design/studio.html#empty), [states](design/studio.html#states) |
| Светлая и тёмная темы, плотность, английский и русский | 1 | [account](design/studio.html#account) |
| Всё доступно с телефона; установка на экран «Домой» и push | 1, 3 | [install](design/studio.html#install), [account](design/studio.html#account) |

## Сервис-панель (отдельный режим, необязательная)

| Функция | Этап | Экран |
|---|---|---|
| Список инстансов: здоровье, версия, размер, запросы, ошибки | 2 | [instances](design/studio.html#instances), [instance](design/studio.html#instance) |
| Создать на этом сервере: пустой или пример; адреса API и студии, лимиты; проверка DNS | 2 | [newinstance](design/studio.html#newinstance), [creating](design/studio.html#creating) |
| Первый вход: ключ восстановления и свой пасскей в студии инстанса, панель их не видит | 2 | [recovery](design/studio.html#recovery) |
| Вход из панели в студию инстанса без второго пароля | 2 | [jump](design/studio.html#jump) |
| Кто может войти, с какой ролью и не выше какой; отзыв закрывает открытую студию | 2 | [instpeople](design/studio.html#instpeople), [refused](design/studio.html#refused) |
| Запуск, остановка, лимиты памяти, процессора и диска | 2 | [instset](design/studio.html#instset) |
| Удаление с последним бэкапом | 2 | [instdelete](design/studio.html#instdelete) |
| Подключить уже работающий, в том числе в Docker; отключить и оставить работать | 2 | [attach](design/studio.html#attach), [instset](design/studio.html#instset) |
| Команда панели, журнал, свой бэкап, восстановление списка | 2 | [pteam](design/studio.html#pteam), [pactivity](design/studio.html#pactivity), [panelset](design/studio.html#panelset) |
| Копия инстанса и создание из бэкапа, с подтверждением в исходном | 3 | [newinstance](design/studio.html#newinstance), [instance](design/studio.html#instance) |
| Обновление группой: сначала тестовый, бэкап до, возврат при сбое | 3 | [updates](design/studio.html#updates) |
| База и роль Postgres создаются сами | 3 | [newinstance](design/studio.html#newinstance) |
| Другие серверы и переезд между ними | 5 | [hosts](design/studio.html#hosts), [host](design/studio.html#host), [newhost](design/studio.html#newhost) |

## Командная строка

| Функция | Этап | Экран |
|---|---|---|
| `dev`: сервер, миграции, типы обновляются при сохранении файла, с этапа 3 и функции | 1 | [cli](design/studio.html#cli) |
| `init`, `login`, `link`, `status`, `doctor` | 1 | [cli](design/studio.html#cli) |
| `migration new, diff, list, check, apply, undo` | 1 | [cli](design/studio.html#cli), [migration](design/studio.html#migration) |
| `changes list, show, open, apply, discard` | 1 | [cli](design/studio.html#cli), [changes](design/studio.html#changes) |
| `rules test, explain, show --sql` | 1 | [cli](design/studio.html#cli), [rls](design/studio.html#rls) |
| `backup create, list, check, restore, key` | 1 | [cli](design/studio.html#cli), [backups](design/studio.html#backups) |
| `db shell, query, seed, reset` | 1 | [cli](design/studio.html#cli) |
| `gen …` (см. генераторы), `mcp`, `skill` | 1 | [cli](design/studio.html#cli), [codegen](design/studio.html#codegen) |
| `secret set, list, remove`; `config pull, push` | 2 | [cli](design/studio.html#cli), [secrets](design/studio.html#secrets) |
| `functions new, build, push, run, logs` | 3 | [cli](design/studio.html#cli), [functions](design/studio.html#functions) |
| `instance …`, `panel …`, `host join` | 2 | [cli](design/studio.html#cli), [newinstance](design/studio.html#newinstance), [attach](design/studio.html#attach) |
| Для скриптов и CI: `--json`, `--dry-run`, `--no-input`, свои коды выхода (3 есть разница, 4 нужен человек), токен для CI | 1 | [cli](design/studio.html#cli), [keynew](design/studio.html#keynew) |
| Подсказки в bash, zsh, fish | 1 | — |

## Генераторы кода

| Функция | Этап | Экран |
|---|---|---|
| Типы и клиент TypeScript | 1 | [codegen](design/studio.html#codegen) |
| OpenAPI 3.1 | 1 | [codegen](design/studio.html#codegen), [api](design/studio.html#api) |
| Проверки форм Zod | 1 | [codegen](design/studio.html#codegen) |
| Пример данных по схеме (`seed`) | 1 | [codegen](design/studio.html#codegen) |
| `--check` для CI: код 3, если файлы устарели | 1 | [codegen](design/studio.html#codegen), [cli](design/studio.html#cli) |
| Хуки React | 2 | [codegen](design/studio.html#codegen) |
| Функция и вебхук по образцу | 3 | [codegen](design/studio.html#codegen), [functions](design/studio.html#functions) |
| Типы и клиенты Dart и Swift | 3 | [codegen](design/studio.html#codegen) |
| Типы для Rust, Go, Python, Kotlin | 3 | [codegen](design/studio.html#codegen) |
| Свои шаблоны Jinja | 3 | [codegen](design/studio.html#codegen) |

## MCP и навык для агентов

| Функция | Этап | Экран |
|---|---|---|
| MCP на своей машине: `velesdb mcp`, 13 инструментов: схема, документация, строки по правам, журнал, набор изменений, тесты, типы, бэкап (советник с этапа 2, функции с этапа 3) | 1 | [mcp](design/studio.html#mcp) |
| `velesdb mcp add` прописывает его в Claude Code, Codex, Cursor, Gemini, OpenCode | 1 | [mcp](design/studio.html#mcp) |
| Нет инструментов для SQL, секретов, открытия таблицы всем и удаления; применить в main может только человек | 1 | [mcp](design/studio.html#mcp) |
| Навык проекта: `velesdb skill add` кладёт в репозиторий `SKILL.md` и справочники по правилам, схеме, миграциям и ошибкам | 1 | [mcp](design/studio.html#mcp) |
| Навык обновляется вместе со схемой | 2 | [mcp](design/studio.html#mcp) |
| `llms.txt` проекта | 2 | — |

## Клиенты

| Функция | Этап | Экран |
|---|---|---|
| TypeScript для браузера, Node, Deno, Bun | 1 | [api](design/studio.html#api) |
| Компоненты входа React | 2 | [screens](design/studio.html#screens) |
| Dart и Swift | 3 | [codegen](design/studio.html#codegen) |
| Kotlin | 5 | [codegen](design/studio.html#codegen) |

## Не делаем до 1.0

- **Тенанты в ядре.** Один проект это один инстанс. Нужны компании внутри приложения: своя таблица и правило `record.company == auth.company`.
- GraphQL, реплики для чтения, внешние таблицы (FDW), вход через кошелёк, MySQL, хостинг сайтов, запуск чужих контейнеров, своё облако, совместимость с `supabase-js`.
- A/B-тесты, запись сеансов, тепловые карты.
- Работа приложения без сети с последующим слиянием.
