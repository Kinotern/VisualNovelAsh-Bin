//! 共享脚本 IR 中的视觉特效操作。
define_operations! {
    pub enum EffectOperation {
        Configure => "configure_effect",
        Transition => "transition",
        Fade => "fade",
        StopFade => "stop_fade",
        Blur => "blur",
        StopBlur => "stop_blur",
        Shake => "shake",
        Flash => "flash",
    }
}
