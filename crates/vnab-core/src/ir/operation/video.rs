//! 共享脚本 IR 中的视频操作。

define_operations! {
    pub enum VideoOperation {
        Play => "play_video",
        Stop => "stop_video",
    }
}
