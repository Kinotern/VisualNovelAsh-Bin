//! 共享脚本 IR 中的音频操作。

define_operations! {
    pub enum AudioOperation {
        Play => "play_audio",
        Stop => "stop_audio",
        SetVolume => "set_audio_volume",
        Wait => "wait_audio",
        Control => "control_audio",
        Configure => "configure_audio",
    }
}
