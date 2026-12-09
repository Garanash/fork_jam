# Звуковые карты и низкая задержка в Windows

Это проверяемый каталог основных производителей и семейств аудиоинтерфейсов, а не список всех выпущенных моделей. Полного актуального реестра звуковых карт не существует: одна модель может иметь разные firmware, драйверы, режимы USB/Thunderbolt и ограничения ОС.

**fork_jam не выбирает задержку по названию модели.** Профиль определяется возможностями драйвера, успешным открытием потока, фактическим размером callback и стабильностью под нагрузкой.

## Предпочтительный порядок backend

1. **Фирменный native ASIO** — предпочтителен для профессионального интерфейса. Драйвер сообщает min/max/preferred buffer, granularity и свои input/output latencies. Требует отдельной поддержки ASIO в приложении и установленного драйвера производителя.
2. **WASAPI shared** — универсальный вариант для встроенного звука и class-compliant USB. Текущий backend fork_jam. Малый запрошенный буфер не гарантирует такой же аппаратный буфер или callback.
3. **WASAPI exclusive** — возможен отдельный экспертный режим, но монополизирует устройство и требует обработки форматов и выравнивания буфера.
4. **WDM-KS / WaveRT** — отдельный низкоуровневый backend; в CPAL не входит.

Документация Microsoft:

- [Low Latency Audio](https://learn.microsoft.com/en-us/windows-hardware/drivers/audio/low-latency-audio)
- [IAudioClient3](https://learn.microsoft.com/en-us/windows/win32/api/audioclient/nn-audioclient-iaudioclient3)
- [Exclusive-Mode Streams](https://learn.microsoft.com/en-us/windows/win32/coreaudio/exclusive-mode-streams)
- [WaveRT Port Driver](https://learn.microsoft.com/en-us/windows-hardware/drivers/audio/introducing-the-wavert-port-driver)

## USB / Thunderbolt / PCIe-интерфейсы

| Производитель | Основные семейства | Официальные продукты / драйверы |
|---|---|---|
| RME | Fireface, HDSPe | https://rme-audio.de/downloads.html |
| Focusrite | Scarlett, Clarett, Clarett+ | https://focusrite.com/audio-interfaces · https://downloads.focusrite.com/focusrite |
| Universal Audio | Volt, Apollo, UAD-2 | https://www.uaudio.com/pages/downloads |
| MOTU | UltraLite, AVB/TSN, 16A | https://motu.com/products/download/body.html |
| Steinberg / Yamaha | UR, AXR4U, AXR4T | https://www.steinberg.net/audio-interfaces/ |
| PreSonus | AudioBox, Studio c, Quantum | https://www.presonus.com/pages/support-documents-downloads |
| Audient / EVO | iD, EVO | https://support.audient.com/hc/en-us/articles/54047224171668-Drivers-Software-Downloads |
| Solid State Logic | SSL 1/2/2+/12/18 | https://support.solidstatelogic.com/hc/en-gb/articles/5349706035229-SSL-USB-Audio-ASIO-WDM-Windows-Driver-Downloads |
| Antelope Audio | Zen, Orion | https://en.antelopeaudio.com/audio-interfaces/ |
| Apogee | Duet, Boom, Symphony | https://apogeedigital.com/download-files/ |
| Lynx | E22/E44/AES16e, Hilo, Aurora(n) | https://www.lynxstudio.com/downloads/ |
| MARIAN | Seraph, Clara | https://www.marian.de/updates/?lang=en |
| ESI | Neva, MAYA, MaXiO | https://download.esi-audio.com/ |
| Prism Sound | Lyra, Titan, Atlas | https://www.prismsound.com/music_recording/support_subs/resource.php?rid=120 |
| Behringer | UMC | https://www.behringer.com/en/products/0805-AAR |
| M-Audio | AIR, M-Track | https://www.m-audio.com/support/downloads.html |
| TASCAM | US-HR, SERIES | https://tascam.com/us/support/download |
| Roland | Rubix | https://www.roland.com/global/support/ |
| Arturia | MiniFuse, AudioFuse | https://www.arturia.com/support/downloads-manuals |
| Native Instruments | Komplete Audio | https://support.native-instruments.com/support/solutions/articles/69000882238-native-instruments-drivers-other-files |
| Zoom | AMS, UAC, U-series | https://zoomcorp.com/en/us/support/drivers/ |

Наличие бренда в списке не означает поддержку каждой модели в текущей Windows. Перед выбором ASIO/Thunderbolt нужно сверить конкретную модель, поколение Thunderbolt, firmware и release notes драйвера.

## Consumer- и broadcast-карты

| Производитель | Основные семейства | Официальные продукты / драйверы |
|---|---|---|
| Creative | Sound Blaster Z / AE / Audigy, PCIe и USB | https://us.creative.com/p/sound-blaster · https://support.creative.com/Products/Products.aspx?catid=1 |
| ASUS | Xonar, Essence ST/STX | https://www.asus.com/motherboards-components/sound-cards/ |
| Digigram | ALP, VX, LoLa, UAX, Dante | https://www.digigram.com/products/sound-cards/ · https://www.digigram.com/support/product-support/ |
| AudioScience | ASI5000/6000, AVB, Dante | https://www.audioscience.com/internet/products/sound_cards/soundcards_production.htm · https://www.audioscience.com/internet/download/win_drivers.htm |

Creative и ASUS выпускают модели с разными возможностями: ASIO и поддержка современных Windows должны проверяться на странице конкретной карты. Для старых карт наличие неофициального драйвера не считается подтверждением совместимости. Digigram и AudioScience предоставляют профессиональные WASAPI/WDM и/или ASIO в зависимости от семейства; старые PCX/LCM и другие discontinued-линейки не следует включать в новую низкозадержечную конфигурацию без проверки драйвера.

## Встроенный звук и OEM-кодеки

- **Realtek HD Audio / ALC:** предпочтителен драйвер производителя ноутбука или материнской платы, поскольку общий драйвер может не содержать OEM-настройки. https://www.realtek.com/Download/List?cate_id=593
- **Cirrus Logic:** конечный драйвер зависит от OEM-платформы, SoundWire/ACX и усилителя. Название кодека не определяет допустимый буфер.
- **Synaptics / Conexant AudioSmart:** драйвер обычно распространяется через производителя компьютера.
- **Intel SST:** контроллер/подсистема, а не аналоговый аудиокодек.

Для этих устройств основной путь — WASAPI shared с профилем `Auto`; при треске — `Stable`.

## Профили fork_jam

Все размеры ниже — запрашиваемые кандидаты, а не обещание фактического аппаратного буфера:

- **Auto:** 240 → 480 кадров → выбор драйвера.
- **Low:** 64 → 128 → 240 → 480 кадров → выбор драйвера. Требует проверки на конкретном ПК.
- **Stable:** 480 → 960 кадров → выбор драйвера.

При 48 кГц: 64 кадра ≈ 1,33 мс, 128 ≈ 2,67 мс, 240 = 5 мс, 480 = 10 мс, 960 = 20 мс. Это только длительность одного буфера, **не round-trip latency**.

## Как проверять конкретную карту

1. Установить актуальный драйвер производителя; для ASIO согласовать sample rate в панели драйвера и приложении.
2. Использовать один физический интерфейс для входа и выхода, чтобы избежать clock drift.
3. Начать с `Auto`; `Low` включать только после проверки стабильности.
4. Провести минимум 10–15 минут записи/воспроизведения под характерной CPU/DSP/network load.
5. Контролировать треск, capture overflows, outgoing drops, PLC и изменения callback.
6. Для честного end-to-end значения выполнить физический loopback output → input с импульсным тестом; формула `buffer / sample_rate` не заменяет это измерение.
7. Минимальным считать наименьший **стабильный** буфер, а не наименьший успешно открывшийся.

ASIO4ALL и другие обёртки не считаются эквивалентом фирменного ASIO-драйвера и не гарантируют меньшую задержку.
