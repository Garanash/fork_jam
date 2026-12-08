//! Ошибки аудиотракта.

use thiserror::Error;

#[derive(Debug, Error)]
pub enum AudioError {
    #[error("аудиоустройство не найдено: {0}")]
    DeviceNotFound(String),
    #[error("нет устройства по умолчанию ({0})")]
    NoDefaultDevice(&'static str),
    #[error("неподдерживаемый формат сэмплов устройства: {0}")]
    UnsupportedFormat(String),
    #[error("не удалось построить аудиопоток: {0}")]
    BuildStream(#[from] cpal::BuildStreamError),
    #[error("ошибка запуска потока: {0}")]
    PlayStream(#[from] cpal::PlayStreamError),
    #[error("ошибка запроса конфигурации устройства: {0}")]
    DefaultConfig(#[from] cpal::DefaultStreamConfigError),
    #[error("ошибка перечисления устройств: {0}")]
    Devices(#[from] cpal::DevicesError),
    #[error("ошибка запроса поддерживаемых конфигураций: {0}")]
    SupportedConfigs(#[from] cpal::SupportedStreamConfigsError),
    #[error("ошибка Opus: {0}")]
    Opus(#[from] opus::Error),
}
