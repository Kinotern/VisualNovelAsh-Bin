//! 脚本沙箱：把脚本源码解析成指令，按引擎的规则执行，记录它调用了哪些命令。
//!
//! 立绘怎么拼（哪张身体配哪张表情、表情放在哪）不是引擎的数据，是游戏自己的脚本算出来的；
//! 所以要知道一张立绘由哪些图组成，只能把游戏的绘制例程真的跑一遍。这里只实现“算”的部分：
//!
//! | 写法 | 含义 |
//! |---|---|
//! | `变量=a,b,+,` | 赋值，右边是逆波兰式（到行尾）；`+ - * / %`，`=` 相等、`!` 不等、`> <`，`&` 逻辑与、`|` 逻辑或、`^` 按位与；除以 0 整个式子得 -1 || ^ = ! > <`，`=` 相等、`!` 不等 |
//! | `120,N(条件){ … }N;` | 如果；`122,N(条件){` 否则如果；`121,N{` 否则 |
//! | `123,N(条件){ … }N;` | 循环，条件成立时退出；`124()` 跳出循环，`125()` 回到开头 |
//! | `41("标签"[,文件])` / `42("标签",文件)` / `43()` | 跳转 / 调用 / 返回（文件写 0 是本文件） |
//! | `50("变量",类型)` / `51("变量")` | 声明（类型 1 是字符串）/ 释放 |
//! | `52("变量",值)` | 字符串赋值 |
//! | `54("变量",源,起,止,…)` | 取子串（第 起..=止 个字节） |
//! | `58(变量,a,b)` | 字符串比较，相等得 1 |
//! | `59("变量","格式",参数…)` | 按格式（`%s` `%d` `%02d`）拼字符串 |
//!
//! 其余命令（画图、声音、等待……）一律不执行，只把“命令号 + 算好的参数”记进事件表，由调用的一方解读。
//! 变量 `名字[下标]` 是数组的一项，不写下标就是第 0 项；没赋过值的变量先问 [`Consts`]（全游戏只被赋成同一个常数的变量），
//! 再没有就是 0。执行有步数上限，等输入的循环到上限就停。

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use crate::screen::{Assets, Screen};
use crate::text::Codepage;

fn lower_ascii_or_unicode(s: &str) -> Cow<'_, str> {
    if s.bytes().all(|b| !b.is_ascii_uppercase() && b < 0x80) { Cow::Borrowed(s) } else { Cow::Owned(s.to_lowercase()) }
}

/// 工具侧命令命名信息；数字命令号仍为引擎序列化形式。
/// 命令语义遵循核实过的引擎命令表。
pub struct CommandInfo {
    pub number: u32,
    pub name: &'static str,
    zh: &'static str,
    en: &'static str,
}

macro_rules! commands {
    ($( $number:literal => $name:literal, $zh:literal, $en:literal; )*) => {
        pub const COMMANDS: &[CommandInfo] = &[
            $(CommandInfo { number: $number, name: $name, zh: $zh, en: $en },)*
        ];
    };
}

commands! {
    0 => "load_image", "加载图片到平面", "Load an image into a plane";
    1 => "set_plane_alpha", "设置平面透明标志", "Set plane alpha flag";
    2 => "copy_plane", "复制平面矩形", "Copy a plane rectangle";
    3 => "present_screen", "刷新屏幕", "Present the composited screen";
    4 => "transition_scene", "场景转场", "Transition to the composited scene";
    5 => "line_point_legacy", "计算直线路径点（旧引擎）", "Compute a line point (legacy engine)";
    6 => "get_plane_info", "读取平面图名与尺寸", "Read plane image name and size";
    7 => "set_screen_offset", "设置画面偏移", "Set screen offset";
    8 => "copy_plane_masked", "按遮罩复制平面", "Copy a plane through a mask";
    9 => "blend_plane", "透明混合平面", "Blend a plane with opacity";
    10 => "set_mouth_animation", "设置口型动画项", "Set a mouth-animation entry";
    11 => "set_scene_cache_rect", "设置场景缓存矩形", "Set the scene cache rectangle";
    12 => "render_scene", "合成场景到平面", "Render the scene into a plane";
    13 => "set_image_effect", "设置图像效果", "Set an image effect";
    14 => "swap_layers", "交换显示层", "Swap display layers";
    15 => "set_layer_state", "设置层的显示状态", "Set layer visibility state";
    16 => "hide_child_layer", "关闭子层", "Disable a child layer";
    17 => "set_child_layer", "设置子层及源目标矩形", "Set child layer and source/destination rectangles";
    18 => "clear_layer", "清空显示层", "Clear a display layer";
    19 => "set_layer", "设置显示层", "Set a display layer";
    20 => "set_background", "设置背景", "Set the background";
    21 => "create_plane", "创建图像平面", "Create an image plane";
    22 => "delete_plane", "释放图像平面", "Release an image plane";
    23 => "transition_planes", "在图像平面之间转场", "Transition between image planes";
    24 => "set_message_windows", "设置名字窗与正文窗显示方式", "Set name/message window visibility modes";
    25 => "adjust_plane_levels", "调整平面色阶", "Adjust plane pixel levels";
    26 => "line_point", "计算直线路径点", "Compute a line point";
    30 => "wait_click", "等待点击并记录回溯点", "Wait for a click and record a restore point";
    31 => "get_mouse_mask_color", "读取鼠标处的平面值", "Read the plane value under the mouse";
    32 => "get_mouse_position", "读取鼠标位置", "Read mouse position";
    33 => "mouse_in_rect", "判断鼠标是否位于矩形", "Test whether the mouse is in a rectangle";
    34 => "get_mouse_click", "读取点击状态和坐标", "Read click state and coordinates";
    35 => "set_mouse_cursor", "设置鼠标指针", "Set the mouse cursor";
    36 => "get_key_state", "读取按键状态", "Read key state";
    37 => "set_star_effect", "设置星形粒子效果", "Set the star particle effect";
    38 => "get_mouse_click_simple", "读取点击状态和坐标（简式）", "Read click state and coordinates (simple)";
    39 => "set_mouse_position", "设置鼠标位置", "Set mouse position";
    40 => "set_restore_point", "设置回溯与存档点", "Set a restore/save point";
    41 => "jump_script", "跳转到脚本标签", "Jump to a script label";
    42 => "call_script", "调用脚本子程序", "Call a script subroutine";
    43 => "return_script", "从脚本子程序返回", "Return from a script subroutine";
    44 => "start_timer", "启动计时器", "Start a timer";
    45 => "get_timer", "读取经过的毫秒数", "Read elapsed milliseconds";
    46 => "wait_ms", "等待毫秒数", "Wait for milliseconds";
    47 => "set_scene_title", "设置章节标题", "Set the scene title";
    48 => "wait_timer", "等待计时器达到指定毫秒数", "Wait until a timer reaches the given milliseconds";
    49 => "set_save_thumbnail", "设置存档缩略图", "Set the save thumbnail";
    50 => "declare_variable", "声明变量", "Declare a variable";
    51 => "delete_variable", "释放变量", "Delete a variable";
    52 => "set_string", "设置字符串变量", "Set a string variable";
    53 => "variable_exists", "检查变量是否存在", "Test whether a variable exists";
    54 => "substring_bytes", "按字节取子串", "Copy a substring by byte range";
    55 => "set_integer", "设置整型变量", "Set an integer variable";
    56 => "random_integer", "生成随机整数", "Generate a random integer";
    57 => "integer_to_string", "将数字转换为字符串", "Convert an integer to a string";
    58 => "compare_strings", "比较字符串", "Compare strings";
    59 => "format_string", "格式化字符串", "Format a string";
    60 => "close_movie", "关闭影片", "Close a movie";
    61 => "open_movie", "打开影片", "Open a movie";
    62 => "control_movie", "控制影片播放", "Control movie playback";
    63 => "movie_command_63", "影片命令 63（参数依引擎版本）", "Movie command 63 (arguments depend on engine version)";
    64 => "seek_movie", "定位影片播放时间", "Seek movie playback";
    65 => "get_movie_position", "读取影片播放位置", "Read movie playback position";
    68 => "get_movie_state", "读取影片播放状态", "Read movie playback state";
    70 => "set_choice_layout", "设置选项按钮布局", "Set choice-button layout";
    71 => "set_choice_text", "设置选项文字", "Set choice text";
    72 => "show_choices", "显示选项并等待选择", "Show choices and wait for selection";
    75 => "set_choice_restore_point", "设置选项回溯点", "Set the choice restore point";
    80 => "create_script_thread", "启动脚本线程", "Start a script thread";
    81 => "end_script_thread", "结束脚本线程", "End a script thread";
    82 => "is_script_thread_alive", "检查脚本线程是否存活", "Test whether a script thread is alive";
    83 => "get_current_thread", "读取当前线程号", "Read the current thread number";
    84 => "enter_thread_exclusive", "进入脚本互斥访问", "Enter script-thread exclusive access";
    85 => "leave_thread_exclusive", "退出脚本互斥访问", "Leave script-thread exclusive access";
    86 => "yield_thread", "让出执行并处理消息", "Yield and process messages";
    87 => "suspend_script_thread", "挂起脚本线程", "Suspend a script thread";
    88 => "resume_script_thread", "恢复脚本线程", "Resume a script thread";
    89 => "get_script_thread_running", "读取线程运行标志", "Read the script-thread running flag";
    90 => "open_text_input", "打开文本输入框", "Open the text-input window";
    91 => "configure_text_input", "设置文本输入框", "Configure the text-input window";
    92 => "is_text_input_open", "检查文本输入框状态", "Test whether the text-input window is open";
    93 => "get_text_input", "取得文本输入内容", "Get the text-input contents";
    94 => "close_text_input", "关闭文本输入框", "Close the text-input window";
    100 => "play_sound", "播放声音", "Play a sound";
    101 => "nop_101", "空操作", "No operation";
    110 => "load_window_image", "加载窗口图片", "Load a window image";
    111 => "set_message_window_rects", "设置正文窗口矩形", "Set message-window rectangles";
    112 => "set_name_window_rects", "设置名字窗口矩形", "Set name-window rectangles";
    113 => "run_message_menu", "运行消息窗口菜单", "Run the message-window menu";
    114 => "draw_plane_text", "在图像平面绘制文字", "Draw text into an image plane";
    115 => "hide_layer_with_window", "随文字窗口隐藏显示层", "Hide a layer together with the message window";
    130 => "show_music_gallery", "打开音乐鉴赏", "Open the music gallery";
    131 => "show_cg_gallery", "打开 CG 鉴赏", "Open the CG gallery";
    132 => "show_scene_gallery", "打开回想鉴赏", "Open the scene gallery";
    133 => "close_game", "关闭游戏窗口", "Close the game window";
    134 => "clear_all_layers", "清空全部显示层", "Clear all display layers";
    135 => "show_config_window", "打开设置窗口", "Open the configuration window";
    136 => "show_save_screen", "打开存档界面", "Open the save screen";
    137 => "show_load_screen", "打开读档界面", "Open the load screen";
    138 => "clear_local_integers", "清空局部整型变量", "Clear all local integer variables";
    139 => "show_config_page", "打开游戏内设置页", "Open an in-game configuration page";
    140 => "end_replay_scene", "结束回想场景", "End the replay scene";
    141 => "show_config_dialog", "打开设置对话框", "Open the configuration dialog";
    142 => "clear_message_history", "清空正文与回想记录（部分新版为空操作）", "Clear message/history state (no operation in some newer engines)";
    143 => "set_message_text", "设置当前正文", "Set the current message text";
    144 => "quick_save", "快速存档", "Quick save";
    145 => "quick_load", "快速读档", "Quick load";
    146 => "return_to_title", "返回标题画面", "Return to the title screen";
    147 => "show_system_screen", "打开系统画面", "Open a system screen";
    148 => "nop_148", "空操作", "No operation";
    149 => "clear_backlog", "清空回想记录", "Clear the backlog";
    150 => "set_font", "设置字体槽", "Set a font slot";
    151 => "set_name_format", "设置说话人名字格式", "Set speaker-name formatting";
    152 => "type_text_layer", "在文字层逐字显示文本", "Type text into a text layer";
    153 => "get_message_text_nonempty", "取得当前正文（空时填全角空格）", "Get current message text (full-width space when empty)";
    154 => "set_message_colors", "设置已读和未读文字颜色", "Set read/unread message colors";
    155 => "draw_text_layer", "在文字层绘制文本", "Draw text into a text layer";
    156 => "set_text_layer", "设置文字层", "Set a text layer";
    157 => "clear_text_layer_rect", "清除文字层矩形", "Clear a text-layer rectangle";
    158 => "disable_text_layer", "关闭文字层", "Disable a text layer";
    159 => "draw_text", "绘制字符串", "Draw a string";
    160 => "get_message_text", "取得当前正文", "Get the current message text";
    161 => "set_message_text_new", "设置当前正文（新引擎）", "Set current message text (newer engine)";
    170 => "engine_variant_170", "版本相关命令 170（旧版填表，新版写全局存档）", "Engine-dependent command 170 (legacy table fill, newer global save)";
    171 => "write_global_save", "写全局存档", "Write global save data";
    172 => "prompt_string", "对话框输入字符串", "Prompt for a string";
    173 => "string_to_integer", "字符串转整数", "Convert a string to an integer";
    193 => "get_local_time", "取得本地日期时间", "Get the local date and time";
    194 => "nop_194", "空操作", "No operation";
    195 => "clear_message_state_variant", "清正文状态或空操作（依版本）", "Clear message state or no operation (engine-dependent)";
    196 => "auto_save", "执行自动存档", "Perform an automatic save";
    198 => "clear_audio_sequence", "清空连续播放列表", "Clear the sequential-audio list";
    199 => "append_audio_sequence", "向连续播放列表追加音频", "Append audio to the sequential-audio list";
}

/// 可编辑脚本导出中使用的稳定英文命令拼写。
pub fn command_name(number: u32) -> Option<&'static str> {
    COMMANDS.binary_search_by_key(&number, |c| c.number).ok().map(|i| COMMANDS[i].name)
}

/// 将命名拼写或未文档化命令的显式 `engine_command_123` 转义还原为引擎数字命令号。
pub fn command_number(name: &str) -> Option<u32> {
    static BY_NAME: OnceLock<HashMap<String, u32>> = OnceLock::new();
    let map = BY_NAME.get_or_init(|| COMMANDS.iter().map(|c| (c.name.to_ascii_lowercase(), c.number)).collect());
    map.get(lower_ascii_or_unicode(name).as_ref()).copied().or_else(|| name.strip_prefix("engine_command_")?.parse().ok())
}

/// 当前语言的命令说明，供文本表与文档共用。
pub fn command_description(number: u32) -> Option<&'static str> {
    COMMANDS.binary_search_by_key(&number, |c| c.number).ok().map(|i| if crate::i18n::zh() { COMMANDS[i].zh } else { COMMANDS[i].en })
}

/// 仅替换每条格式化语句开头的命令记号。
/// 参数、字符串、注释及反引号原始记录的字节保持不变。
pub fn command_names(source: &str, named: bool) -> Cow<'_, str> {
    let mut output: Option<String> = None;
    let mut offset = 0usize;
    for line in source.split_inclusive('\n') {
        let trimmed = line.trim_start_matches([' ', '\t']);
        let indent = line.len() - trimmed.len();
        let first_ok = trimmed.as_bytes().first().is_some_and(|b| if named { b.is_ascii_digit() } else { b.is_ascii_alphabetic() });
        let mut replaced = false;
        if first_ok {
            let end = trimmed.bytes().take_while(|byte| byte.is_ascii_alphanumeric() || *byte == b'_').count();
            let token = &trimmed[..end];
            if end != 0 && trimmed.as_bytes().get(end) == Some(&b'(') {
                let replacement = if named {
                    token.parse::<u32>().ok().map(|number| {
                        if token == number.to_string() {
                            command_name(number).map(Cow::Borrowed).unwrap_or_else(|| Cow::Owned(format!("engine_command_{token}")))
                        } else {
                            Cow::Owned(format!("engine_command_{token}"))
                        }
                    })
                } else if let Some(digits) =
                    token.strip_prefix("engine_command_").filter(|digits| !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit()))
                {
                    Some(Cow::Borrowed(digits))
                } else {
                    command_number(token).map(|number| Cow::Owned(number.to_string()))
                };
                if let Some(replacement) = replacement {
                    let out = output.get_or_insert_with(|| {
                        let mut s = String::with_capacity(source.len());
                        s.push_str(&source[..offset]);
                        s
                    });
                    out.push_str(&line[..indent]);
                    out.push_str(&replacement);
                    out.push_str(&trimmed[end..]);
                    replaced = true;
                }
            }
        }
        if !replaced && let Some(out) = output.as_mut() {
            out.push_str(line);
        }
        offset += line.len();
    }
    match output {
        Some(out) => Cow::Owned(out),
        None => Cow::Borrowed(source),
    }
}

/// 排过版的文本写回时把命令名换回号（[`command_names`] 的反面）。语句开头写成 `名字(` 的，名字必须是
/// 命令表里的名字、`engine_command_号`、号本身，或排版用的 `text` / `name` / `speaker`；别的（拼错的命令名）报错，不原样留下。
pub fn command_numbers(source: &str) -> anyhow::Result<String> {
    for (n, line) in source.lines().enumerate() {
        let trimmed = line.trim_start_matches([' ', '\t']);
        if trimmed.starts_with(['`', ';', '/', '$', '~', '#', '!', '&']) {
            continue;
        }
        let end = trimmed.bytes().take_while(|byte| byte.is_ascii_alphanumeric() || *byte == b'_').count();
        let token = &trimmed[..end];
        if end == 0 || trimmed.as_bytes().get(end) != Some(&b'(') || matches!(token, "text" | "name" | "speaker") || token.starts_with('_') {
            continue;
        }
        let digits = token.strip_prefix("engine_command_").unwrap_or(token);
        if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) || command_number(token).is_some() {
            continue;
        }
        anyhow::bail!("{}", trf!("正文第 {} 行：未知命令名 {token}", "body line {}: unknown command name {token}", n + 1));
    }
    Ok(command_names(source, false).into_owned())
}

/// 值：整数或字符串。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Value {
    Int(i64),
    Str(String),
}

impl Value {
    pub fn int(&self) -> i64 {
        match self {
            Value::Int(v) => *v,
            Value::Str(s) => s.trim().parse().unwrap_or(0),
        }
    }

    pub fn text(&self) -> String {
        match self {
            Value::Int(v) => v.to_string(),
            Value::Str(s) => s.clone(),
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Str(s) => Some(s),
            Value::Int(_) => None,
        }
    }
}

/// 变量引用：名字 + 下标。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Var {
    pub name: String,
    pub index: Option<Box<Operand>>,
}

/// 参数 / 逆波兰式里的一项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Operand {
    Int(i64),
    Str(String),
    Var(Var),
    /// 运算符，或参数位置上的 `\`（用默认值）。
    Op(char),
    /// 空（逆波兰式末尾逗号后面什么也没有）。
    Empty,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockKind {
    If,
    ElseIf,
    Else,
    /// 条件成立时退出的循环。
    Loop,
    /// 没见过的块命令：当成总是执行一次。
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ins {
    Cmd {
        num: u32,
        args: Vec<Operand>,
    },
    Assign {
        var: Var,
        expr: Vec<Operand>,
    },
    /// 块开头；`end` 是配对的 [`Ins::Close`] 的位置。
    Open {
        kind: BlockKind,
        cond: Vec<Operand>,
        end: usize,
    },
    /// 块结尾；`open` 是配对的块开头。
    Close {
        open: usize,
    },
    /// `124()`：跳到所在循环的结尾之后（`end` 是那个循环的 Close）。
    Break {
        end: usize,
    },
    /// `125()`：回到所在循环的开头重新判断条件（`open` 是那个循环的 Open）。
    Continue {
        open: usize,
    },
    Label(String),
    /// `#名字`：下一句的说话人（执行时什么也不做，给分析用）。
    Speaker(String),
}

/// 解析好的一个脚本。
#[derive(Debug, Clone, Default)]
pub struct Program {
    pub code: Vec<Ins>,
    /// 标签名（小写）→ 指令位置。
    pub labels: HashMap<String, usize>,
    /// 每条指令在几层块里面（块开头、结尾算在外面那层）。
    pub depth: Vec<u16>,
}

fn is_ident(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_' || c == b'@' || c == b':' || c >= 0x80
}

/// 解析一项：字符串、数字、变量（可带下标）、运算符。
pub fn operand(s: &str) -> Operand {
    let s = s.trim();
    if s.is_empty() {
        return Operand::Empty;
    }
    if let Some(inner) = s.strip_prefix('"') {
        return Operand::Str(inner.strip_suffix('"').unwrap_or(inner).to_owned());
    }
    if let Ok(v) = s.parse::<i64>() {
        return Operand::Int(v);
    }
    let b = s.as_bytes();
    if is_ident(b[0]) {
        let end = b.iter().position(|&c| !is_ident(c)).unwrap_or(b.len());
        let index = (b.get(end) == Some(&b'[')).then(|| Box::new(operand(s[end + 1..].strip_suffix(']').unwrap_or(&s[end + 1..]))));
        return Operand::Var(Var { name: s[..end].to_owned(), index });
    }
    Operand::Op(s.chars().next().unwrap_or(' '))
}

/// 按最外层的逗号切开（引号、方括号里面的不算）。
fn split_args(s: &str) -> Vec<Operand> {
    let b = s.as_bytes();
    let (mut out, mut start, mut depth, mut quoted) = (Vec::new(), 0, 0i32, false);
    for (i, &c) in b.iter().enumerate() {
        match c {
            b'"' => quoted = !quoted,
            b'[' if !quoted => depth += 1,
            b']' if !quoted => depth -= 1,
            b',' if !quoted && depth <= 0 => {
                out.push(operand(&s[start..i]));
                start = i + 1;
            }
            _ => {}
        }
    }
    if start < b.len() || !out.is_empty() {
        out.push(operand(&s[start..]));
    }
    out
}

/// 从 `(` 之后找配对的 `)`（引号里的不算）。返回 `)` 的位置。
fn close_paren(b: &[u8], from: usize) -> usize {
    let mut quoted = false;
    for (i, &c) in b.iter().enumerate().skip(from) {
        match c {
            b'"' => quoted = !quoted,
            b')' if !quoted => return i,
            b'\n' if !quoted => return i,
            _ => {}
        }
    }
    b.len()
}

impl Program {
    /// 解析脚本正文（解码后的文本）。不认识的东西跳过——这是给沙箱用的，不要求无损。
    pub fn parse(body: &str) -> Self {
        let named = command_names(body, false);
        let body = named.as_ref();
        let b = body.as_bytes();
        let mut code: Vec<Ins> = Vec::new();
        let mut labels = HashMap::new();
        // 没闭合的块：(块号, Open 的位置)；以及当前嵌套中的循环栈（用于 O(1) 绑定 break / continue）。
        let mut open: Vec<(u32, usize)> = Vec::new();
        let mut open_loops: Vec<usize> = Vec::new();
        let mut breaks: Vec<(usize, usize)> = Vec::new();
        let mut i = 0;
        let eol = |from: usize| from + b[from..].iter().position(|&c| c == b'\r' || c == b'\n').unwrap_or(b.len() - from);
        while i < b.len() {
            let c = b[i];
            match c {
                b'$' => {
                    let end = eol(i);
                    let name = body[i + 1..end].trim().to_owned();
                    labels.entry(name.to_lowercase()).or_insert(code.len());
                    code.push(Ins::Label(name));
                    i = end;
                }
                // 注释（到行尾）和回想里的注释文。
                b'/' | b';' | b'~' => i = eol(i),
                b'#' | b'!' => {
                    let end = eol(i);
                    let name = body[i + 1..end].split([',', '=']).next().unwrap_or_default().trim();
                    // `#:变量` 也留着（图库把变量换成它的初值）。
                    if !name.is_empty() {
                        code.push(Ins::Speaker(name.to_owned()));
                    }
                    i = end;
                }
                b'&' => {
                    // 正文：&编号"……" 或 &编号'……'（引擎分词器同时认双引号与单引号）。
                    let mut j = i + 1;
                    while j < b.len() && b[j].is_ascii_digit() {
                        j += 1;
                    }
                    if let Some(&q @ (b'"' | b'\'')) = b.get(j) {
                        j += 1 + b[j + 1..].iter().position(|&c| c == q).unwrap_or(b.len() - j - 1) + 1;
                    }
                    i = j.min(b.len()).max(i + 1);
                }
                b'}' => {
                    let mut j = i + 1;
                    while j < b.len() && b[j].is_ascii_digit() {
                        j += 1;
                    }
                    let id: u32 = body[i + 1..j].parse().unwrap_or(u32::MAX);
                    if b.get(j) == Some(&b';') {
                        j += 1;
                    }
                    // 找配对的块（正常就是最里面那个）。
                    if let Some(at) = open.iter().rposition(|&(n, _)| n == id) {
                        let (_, start) = open[at];
                        open.truncate(at);
                        while open_loops.last().is_some_and(|&top| top >= start) {
                            open_loops.pop();
                        }
                        let here = code.len();
                        if let Ins::Open { end, .. } = &mut code[start] {
                            *end = here;
                        }
                        code.push(Ins::Close { open: start });
                    }
                    i = j;
                }
                b'0'..=b'9' => {
                    let mut j = i;
                    while j < b.len() && b[j].is_ascii_digit() {
                        j += 1;
                    }
                    let num: u32 = body[i..j].parse().unwrap_or(u32::MAX);
                    if b.get(j) == Some(&b'(') {
                        let end = close_paren(b, j + 1);
                        if num == 124 {
                            if let Some(&loop_open) = open_loops.last() {
                                breaks.push((code.len(), loop_open));
                            }
                            code.push(Ins::Break { end: usize::MAX });
                        } else if num == 125 {
                            code.push(Ins::Continue { open: open_loops.last().copied().unwrap_or(usize::MAX) });
                        } else {
                            code.push(Ins::Cmd { num, args: split_args(&body[j + 1..end]) });
                        }
                        i = (end + 1).min(b.len());
                    } else if b.get(j) == Some(&b',') {
                        // 块：命令号,块号(条件){  或  命令号,块号{
                        let mut k = j + 1;
                        while k < b.len() && b[k].is_ascii_digit() {
                            k += 1;
                        }
                        let id: u32 = body[j + 1..k].parse().unwrap_or(u32::MAX);
                        let mut cond = Vec::new();
                        if b.get(k) == Some(&b'(') {
                            let end = close_paren(b, k + 1);
                            cond = split_args(&body[k + 1..end]);
                            k = (end + 1).min(b.len());
                        }
                        if b.get(k) == Some(&b'{') {
                            let kind = match num {
                                120 => BlockKind::If,
                                121 => BlockKind::Else,
                                122 => BlockKind::ElseIf,
                                123 => BlockKind::Loop,
                                _ => BlockKind::Other,
                            };
                            let start = code.len();
                            open.push((id, start));
                            if kind == BlockKind::Loop {
                                open_loops.push(start);
                            }
                            code.push(Ins::Open { kind, cond, end: usize::MAX });
                            i = k + 1;
                        } else {
                            i = j + 1;
                        }
                    } else {
                        i = j.max(i + 1);
                    }
                }
                _ if is_ident(c) => {
                    // 赋值：变量=逆波兰式，到行尾。
                    let end = eol(i);
                    let line = &body[i..end];
                    if let Some((lhs, rhs)) = line.split_once('=')
                        && !lhs.contains(['(', '"', ','])
                        && let Operand::Var(var) = operand(lhs)
                    {
                        code.push(Ins::Assign { var, expr: split_args(rhs) });
                    }
                    i = end;
                }
                _ => i += 1,
            }
        }
        // 没闭合的块：收在末尾。
        while let Some((_, start)) = open.pop() {
            let here = code.len();
            if let Ins::Open { end, .. } = &mut code[start] {
                *end = here;
            }
            code.push(Ins::Close { open: start });
        }
        // 124 跳到包着它的最里层循环之后（直接按 open_loops 绑定的循环头查关闭位置）。
        for (at, loop_open) in breaks {
            if let Ins::Open { end: loop_end, .. } = code[loop_open]
                && let Ins::Break { end } = &mut code[at]
            {
                *end = loop_end;
            }
        }
        let mut depth = Vec::with_capacity(code.len());
        let mut d = 0u16;
        for ins in &code {
            match ins {
                Ins::Open { .. } => {
                    depth.push(d);
                    d += 1;
                }
                Ins::Close { .. } => {
                    d = d.saturating_sub(1);
                    depth.push(d);
                }
                _ => depth.push(d),
            }
        }
        Program { code, labels, depth }
    }
}

/// 变量名（小写） → 把字符串形式的变量引用（`"_Name"`、`"_Name[2]"`）拆开。
fn var_of(text: &str) -> Option<Var> {
    match operand(text) {
        Operand::Var(v) => Some(v),
        _ => None,
    }
}

/// 按常量下标（`Some(k)`，缺省下标归到 `Some(0)`）和动态下标（`None`）分桶存放赋值。
/// 每条记录附带插入序号 `seq`，便于 `initial()` 按原始倒序合并常量桶与动态桶。
type AssignEntry = (usize, Option<Operand>, Option<Vec<Operand>>);
type Assigns = HashMap<(String, Option<i64>), Vec<AssignEntry>>;

fn index_bucket(index: Option<&Operand>) -> Option<i64> {
    match index {
        None => Some(0),
        Some(Operand::Int(v)) => Some(*v),
        Some(_) => None,
    }
}

/// 全游戏的常数：只被赋成同一个常数的变量（引擎启动时由游戏的定义脚本设好的那些）。
pub struct Consts {
    /// `(变量名小写, 常量下标或 None 动态桶)` → 对应赋值列表；`None` 的右边是“算不出常数”。
    assigns: Assigns,
    /// `(变量名小写, 常量下标或 None 动态桶)` → 声明它（命令 50）的那个脚本里、按顺序对它的赋值：游戏开始时的初值。
    initials: Assigns,
    memo: RefCell<HashMap<(String, i64), Option<Value>>>,
    initial_memo: RefCell<HashMap<(String, i64), Option<Value>>>,
}

impl Consts {
    pub fn new<'p>(programs: impl IntoIterator<Item = &'p Program>) -> Self {
        let mut assigns: Assigns = HashMap::new();
        let mut initials: Assigns = HashMap::new();
        let mut seq = 0usize;
        let mut push_entry = |map: &mut Assigns, name: String, index: Option<Operand>, expr: Option<Vec<Operand>>| {
            let bucket = index_bucket(index.as_ref());
            let s = seq;
            seq += 1;
            map.entry((name, bucket)).or_default().push((s, index, expr));
        };
        for p in programs {
            // 这个脚本声明的变量（游戏的定义脚本：声明完接着赋初值）。
            let declared: HashSet<String> = p
                .code
                .iter()
                .filter_map(|ins| match ins {
                    Ins::Cmd { num: 50, args } => match args.first() {
                        Some(Operand::Str(name)) => var_of(name).map(|v| v.name.to_lowercase()),
                        _ => None,
                    },
                    _ => None,
                })
                .collect();
            for ins in &p.code {
                match ins {
                    Ins::Assign { var, expr } => {
                        let lower = var.name.to_lowercase();
                        let idx = var.index.as_deref().cloned();
                        if declared.contains(&lower) {
                            push_entry(&mut initials, lower.clone(), idx.clone(), Some(expr.clone()));
                        }
                        push_entry(&mut assigns, lower, idx, Some(expr.clone()));
                    }
                    // 字符串赋值、拼接、取子串、比较、声明：字面量的算常数，其余算不出。
                    Ins::Cmd { num: 52, args } => {
                        if let Some(Operand::Str(name)) = args.first()
                            && let Some(v) = var_of(name)
                        {
                            let value = match args.get(1) {
                                Some(lit @ Operand::Str(_)) => Some(vec![lit.clone()]),
                                _ => None,
                            };
                            push_entry(&mut assigns, v.name.to_lowercase(), v.index.as_deref().cloned(), value);
                        }
                    }
                    Ins::Cmd { num: 54 | 59, args } => {
                        if let Some(Operand::Str(name)) = args.first()
                            && let Some(v) = var_of(name)
                        {
                            push_entry(&mut assigns, v.name.to_lowercase(), v.index.as_deref().cloned(), None);
                        }
                    }
                    Ins::Cmd { num: 58, args } => {
                        if let Some(Operand::Var(v)) = args.first() {
                            push_entry(&mut assigns, v.name.to_lowercase(), v.index.as_deref().cloned(), None);
                        }
                    }
                    _ => {}
                }
            }
        }
        Consts { assigns, initials, memo: RefCell::new(HashMap::new()), initial_memo: RefCell::new(HashMap::new()) }
    }

    /// 变量 `name[idx]` 在游戏开始时的值：声明它的脚本里最后一次给它赋的、算得出的值
    /// （剧情里会改的开关，比如换皮肤、换衣服：不是常数，但沙箱用初值就能画出图）。
    pub fn initial(&self, name: &str, idx: i64) -> Option<Value> {
        let key = (lower_ascii_or_unicode(name).into_owned(), idx);
        if let Some(v) = self.initial_memo.borrow().get(&key) {
            return v.clone();
        }
        let s_slice = self.initials.get(&(key.0.clone(), Some(idx))).map(Vec::as_slice).unwrap_or(&[]);
        let d_slice = self.initials.get(&(key.0.clone(), None)).map(Vec::as_slice).unwrap_or(&[]);
        let (mut si, mut di) = (s_slice.len(), d_slice.len());
        let mut found = None;
        while si > 0 || di > 0 {
            let take_static = if si > 0 && di > 0 { s_slice[si - 1].0 > d_slice[di - 1].0 } else { si > 0 };
            if take_static {
                si -= 1;
                if let Some(expr) = s_slice[si].2.as_ref()
                    && let Some(v) = rpn(expr, &mut |o| self.eval(o, 1))
                {
                    found = Some(v);
                    break;
                }
            } else {
                di -= 1;
                let (_, index, expr) = &d_slice[di];
                let at = match index {
                    Some(i) => self.eval(i, 1).map(|v| v.int()),
                    None => Some(0),
                };
                if at == Some(idx)
                    && let Some(expr) = expr.as_ref()
                    && let Some(v) = rpn(expr, &mut |o| self.eval(o, 1))
                {
                    found = Some(v);
                    break;
                }
            }
        }
        self.initial_memo.borrow_mut().insert(key, found.clone());
        found
    }

    fn eval(&self, o: &Operand, depth: u32) -> Option<Value> {
        match o {
            Operand::Int(v) => Some(Value::Int(*v)),
            Operand::Str(s) => Some(Value::Str(s.clone())),
            Operand::Var(v) => {
                let idx = match &v.index {
                    Some(i) => self.eval(i, depth + 1)?.int(),
                    None => 0,
                };
                self.get_at(&v.name, idx, depth + 1)
            }
            _ => None,
        }
    }

    fn get_at(&self, name: &str, idx: i64, depth: u32) -> Option<Value> {
        if depth > 16 {
            return None;
        }
        let key = (lower_ascii_or_unicode(name).into_owned(), idx);
        if let Some(v) = self.memo.borrow().get(&key) {
            return v.clone();
        }
        // 先占位，免得自己引用自己时转圈。
        self.memo.borrow_mut().insert(key.clone(), None);
        let found = (|| {
            let static_list = self.assigns.get(&(key.0.clone(), Some(idx)));
            let dyn_list = self.assigns.get(&(key.0.clone(), None));
            if static_list.is_none() && dyn_list.is_none() {
                return None;
            }
            let mut value: Option<Value> = None;
            if let Some(list) = static_list {
                for (_, _, expr) in list {
                    let v = rpn(expr.as_ref()?, &mut |o| self.eval(o, depth + 1))?;
                    match &value {
                        Some(old) if *old != v => return None,
                        _ => value = Some(v),
                    }
                }
            }
            if let Some(list) = dyn_list {
                for (_, index, expr) in list {
                    let at = match index {
                        Some(i) => self.eval(i, depth + 1)?.int(),
                        None => 0,
                    };
                    if at != idx {
                        continue;
                    }
                    let v = rpn(expr.as_ref()?, &mut |o| self.eval(o, depth + 1))?;
                    match &value {
                        Some(old) if *old != v => return None,
                        _ => value = Some(v),
                    }
                }
            }
            value
        })();
        self.memo.borrow_mut().insert(key, found.clone());
        found
    }

    /// 只含数、字符串和常数变量的逆波兰式的值。
    pub fn constant(&self, expr: &[Operand]) -> Option<Value> {
        rpn(expr, &mut |o| self.eval(o, 0))
    }

    /// 变量 `name[idx]` 的常数值；不是常数（没赋过值、被赋成不同的值、右边算不出）就是 `None`。
    pub fn get(&self, name: &str, idx: i64) -> Option<Value> {
        self.get_at(name, idx, 0)
    }
}

/// 算逆波兰式。`read` 取一项（数、字符串、变量）的值，取不到整个式子就算不出。
fn rpn(expr: &[Operand], read: &mut dyn FnMut(&Operand) -> Option<Value>) -> Option<Value> {
    let mut stack: Vec<Value> = Vec::new();
    for o in expr {
        match o {
            Operand::Empty => {}
            Operand::Op(op) => {
                let (b, a) = (stack.pop()?, stack.pop()?);
                let v = match (op, &a, &b) {
                    ('=', Value::Str(x), Value::Str(y)) => (x == y) as i64,
                    ('!', Value::Str(x), Value::Str(y)) => (x != y) as i64,
                    _ => {
                        let (x, y) = (a.int(), b.int());
                        match op {
                            '+' => x.wrapping_add(y),
                            '-' => x.wrapping_sub(y),
                            '*' => x.wrapping_mul(y),
                            // 除以 0：引擎中止整个式子，结果是 -1。
                            '/' | '%' if y == 0 => return Some(Value::Int(-1)),
                            '/' => x.wrapping_div(y),
                            '%' => x.wrapping_rem(y),
                            // 引擎里 & 和 | 是逻辑与 / 或（得 0 或 1），^ 才是按位与。
                            '&' => (x != 0 && y != 0) as i64,
                            '|' => (x != 0 || y != 0) as i64,
                            '^' => x & y,
                            '=' => (x == y) as i64,
                            '!' => (x != y) as i64,
                            '>' => (x > y) as i64,
                            '<' => (x < y) as i64,
                            _ => return None,
                        }
                    }
                };
                stack.push(Value::Int(v));
            }
            other => stack.push(read(other)?),
        }
    }
    stack.pop()
}

/// 执行中记下的一条命令。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    pub num: u32,
    /// 算好的参数；`\`（默认值）记成 `None`。
    pub args: Vec<Option<Value>>,
}

/// 按名字（小写）找脚本。
pub trait Library {
    fn program(&self, file: &str) -> Option<&Program>;
}

impl Library for HashMap<String, Program> {
    fn program(&self, file: &str) -> Option<&Program> {
        self.get(lower_ascii_or_unicode(file).as_ref())
    }
}

/// 单个变量槽：绝大多数变量只访问下标 0（`Scalar`），用到非 0 下标时自动升为 `Array`。
#[derive(Debug, Clone)]
enum VarSlot {
    Scalar(Value),
    Array(HashMap<i64, Value>),
}

impl VarSlot {
    fn new(idx: i64, value: Value) -> Self {
        if idx == 0 { Self::Scalar(value) } else { Self::Array(HashMap::from([(idx, value)])) }
    }

    fn get(&self, idx: i64) -> Option<&Value> {
        match self {
            Self::Scalar(v) => (idx == 0).then_some(v),
            Self::Array(m) => m.get(&idx),
        }
    }

    fn insert(&mut self, idx: i64, value: Value) {
        match self {
            Self::Scalar(v) if idx == 0 => *v = value,
            Self::Scalar(_) => {
                let mut m = HashMap::with_capacity(2);
                if let Self::Scalar(old) = std::mem::replace(self, Self::Array(HashMap::new())) {
                    m.insert(0, old);
                }
                m.insert(idx, value);
                *self = Self::Array(m);
            }
            Self::Array(m) => {
                m.insert(idx, value);
            }
        }
    }
}

/// 沙箱的状态（变量和画面），见 [`Machine::snapshot`]。
#[derive(Debug, Clone)]
pub struct Snapshot {
    vars: HashMap<String, VarSlot>,
    screen: Screen,
}

/// 一次执行。
pub struct Machine<'a> {
    lib: &'a dyn Library,
    consts: &'a Consts,
    vars: HashMap<String, VarSlot>,
    /// 还没写就先读了的变量（例程的“输入”），小写名字。
    pub inputs: Vec<String>,
    inputs_set: HashSet<String>,
    written: std::collections::HashSet<String>,
    pub events: Vec<Event>,
    /// 到步数上限才停的。
    pub timed_out: bool,
    /// 画面状态（平面、层、子层），跨调用保留。
    pub screen: Screen,
    /// 装载图片时问图在不在、多大；没有就不维护画面。
    assets: Option<&'a dyn Assets>,
    /// 脚本的实际编码（命令 54/58 按字节切片、比较时使用）。
    codepage: Codepage,
}

impl<'a> Machine<'a> {
    pub fn new(lib: &'a dyn Library, consts: &'a Consts) -> Self {
        Machine {
            lib,
            consts,
            vars: HashMap::new(),
            inputs: Vec::new(),
            inputs_set: HashSet::new(),
            written: Default::default(),
            events: Vec::new(),
            timed_out: false,
            screen: Screen::default(),
            assets: None,
            codepage: crate::game::ENGINE_CODEPAGE,
        }
    }

    /// 指定脚本的实际编码（用于命令 54 按字节取子串与命令 58 按字节比较）。
    pub fn with_codepage(mut self, cp: Codepage) -> Self {
        self.codepage = cp;
        self
    }

    /// 同时维护画面：`assets` 回答图片的大小，`width` × `height` 是屏幕大小（游戏的 EAGLS.INI 里写的）。
    pub fn with_screen(mut self, assets: &'a dyn Assets, width: u32, height: u32) -> Self {
        self.assets = Some(assets);
        self.screen = Screen::new(width, height);
        self
    }

    /// 记下现在的状态（变量和画面），之后可以 [`Machine::restore`] 回来。
    pub fn snapshot(&self) -> Snapshot {
        Snapshot { vars: self.vars.clone(), screen: self.screen.clone() }
    }

    pub fn restore(&mut self, s: Snapshot) {
        self.vars = s.vars;
        self.screen = s.screen;
    }

    /// 开始新的一次执行：变量和画面留着，事件、“输入”和画面的改动记录清空。
    pub fn begin(&mut self) {
        self.events.clear();
        self.inputs.clear();
        self.inputs_set.clear();
        self.written.clear();
        self.timed_out = false;
        self.screen.begin();
    }

    /// 画图命令：更新画面。命令 6 把平面的信息写进变量。
    fn draw(&mut self, num: u32, args: &[Operand]) {
        let Some(assets) = self.assets else { return };
        match num {
            0 => {
                let mut name = args.first().map(|o| self.value(o).text()).unwrap_or_default();
                // 文件名写成带引号的变量名（`0("_CCName",@CC)`）：没有这个名字的图时取变量的值
                // （和正文里一样，半角 _ @ : 开头的是变量）。
                if let Some(Operand::Str(lit)) = args.first()
                    && lit.starts_with(['_', '@', ':'])
                    && assets.image(lit).is_none()
                    && let Some(v) = var_of(lit)
                {
                    name = self.read(&v).text();
                }
                let plane = args.get(1).map(|o| self.value(o).int()).unwrap_or(0);
                let image = (!name.is_empty() && name != "0").then(|| assets.image(&name)).flatten();
                self.screen.load(plane, &name, image);
            }
            6 => {
                let plane = args.first().map(|o| self.value(o).int()).unwrap_or(0);
                let (has, file, w, h) = self.screen.info(plane);
                if let Some(Operand::Var(v)) = args.get(1) {
                    self.write(v, Value::Int(has as i64));
                }
                if has && let Some(var) = args.get(2).map(|o| self.value(o).text()).as_deref().and_then(var_of) {
                    self.write(&var, Value::Str(file));
                }
                for (n, v) in [(3, w), (4, h)] {
                    if has && let Some(Operand::Var(var)) = args.get(n) {
                        self.write(var, Value::Int(i64::from(v)));
                    }
                }
            }
            _ => {
                let ints: Vec<Option<i64>> = args
                    .iter()
                    .map(|o| match o {
                        Operand::Op('\\') => None,
                        Operand::Op(_) | Operand::Empty => Some(0),
                        other => Some(self.value(other).int()),
                    })
                    .collect();
                self.screen.command(num, &ints);
            }
        }
    }

    /// 这次执行中例程是否先读了还没写的变量 `name`（小写名）。
    pub fn has_input(&self, name: &str) -> bool {
        self.inputs_set.contains(name)
    }

    pub fn set(&mut self, name: &str, idx: i64, v: Value) {
        let lower = lower_ascii_or_unicode(name);
        if let Some(slot) = self.vars.get_mut(lower.as_ref()) {
            slot.insert(idx, v);
        } else {
            self.vars.insert(lower.into_owned(), VarSlot::new(idx, v));
        }
    }

    fn index(&mut self, v: &Var) -> i64 {
        match &v.index {
            Some(i) => {
                let i = (**i).clone();
                self.value(&i).int()
            }
            None => 0,
        }
    }

    fn read(&mut self, v: &Var) -> Value {
        let idx = self.index(v);
        let name = lower_ascii_or_unicode(&v.name);
        if let Some(slot) = self.vars.get(name.as_ref())
            && let Some(x) = slot.get(idx)
        {
            let val = x.clone();
            if !self.written.contains(name.as_ref()) && !self.inputs_set.contains(name.as_ref()) {
                let owned = name.into_owned();
                self.inputs_set.insert(owned.clone());
                self.inputs.push(owned);
            }
            return val;
        }
        self.consts.get(name.as_ref(), idx).or_else(|| self.consts.initial(name.as_ref(), idx)).unwrap_or(Value::Int(0))
    }

    fn write(&mut self, v: &Var, value: Value) {
        let idx = self.index(v);
        let name = lower_ascii_or_unicode(&v.name);
        if !self.written.contains(name.as_ref()) {
            self.written.insert(name.as_ref().to_owned());
        }
        if let Some(slot) = self.vars.get_mut(name.as_ref()) {
            slot.insert(idx, value);
        } else {
            self.vars.insert(name.into_owned(), VarSlot::new(idx, value));
        }
    }

    fn value(&mut self, o: &Operand) -> Value {
        match o {
            Operand::Int(v) => Value::Int(*v),
            Operand::Str(s) => Value::Str(s.clone()),
            Operand::Var(v) => self.read(v),
            Operand::Op(_) | Operand::Empty => Value::Int(0),
        }
    }

    fn cond(&mut self, expr: &[Operand]) -> bool {
        rpn(expr, &mut |o| Some(self.value(o))).is_some_and(|v| v.int() != 0)
    }

    /// 按 `%s` / `%d` / `%02d` 拼字符串。
    fn format(&mut self, fmt: &str, args: &[Operand]) -> String {
        let mut out = String::new();
        let mut next = args.iter();
        let mut chars = fmt.chars().peekable();
        while let Some(c) = chars.next() {
            if c != '%' {
                out.push(c);
                continue;
            }
            let mut spec = String::new();
            while let Some(&d) = chars.peek() {
                if d.is_ascii_digit() {
                    spec.push(d);
                    chars.next();
                } else {
                    break;
                }
            }
            match chars.next() {
                Some('%') => out.push('%'),
                Some(kind) => {
                    let v = next.next().map(|o| self.value(o)).unwrap_or(Value::Int(0));
                    let text = if kind == 's' { v.text() } else { v.int().to_string() };
                    let width: usize = spec.trim_start_matches('0').parse().unwrap_or(0);
                    let pad = if spec.starts_with('0') && kind != 's' { '0' } else { ' ' };
                    for _ in text.chars().count()..width {
                        out.push(pad);
                    }
                    out.push_str(&text);
                }
                None => out.push('%'),
            }
        }
        out
    }

    /// 执行一条不改流程的语句（赋值、跳转 / 调用 / 返回以外的命令）；块、标签、跳转之类的什么也不做。
    /// 顺着剧本往下走、不进分支的时候用它。
    pub fn exec(&mut self, ins: &Ins) {
        match ins {
            Ins::Assign { var, expr } => {
                if let Some(v) = rpn(expr, &mut |o| Some(self.value(o))) {
                    self.write(var, v);
                }
            }
            Ins::Cmd { num, args } if !matches!(num, 41..=43) => self.command(*num, args),
            _ => {}
        }
    }

    /// 跳转 / 调用 / 返回以外的命令。
    fn command(&mut self, num: u32, args: &[Operand]) {
        match num {
            50 | 51 => {
                if let Some(v) = args.first().map(|o| self.value(o).text()).as_deref().and_then(var_of) {
                    let name = v.name.to_lowercase();
                    if !self.written.contains(&name) {
                        self.written.insert(name.clone());
                    }
                    if num == 50 {
                        let init = if args.get(1).map(|o| self.value(o).int()) == Some(1) { Value::Str(String::new()) } else { Value::Int(0) };
                        self.vars.insert(name, VarSlot::Scalar(init));
                    } else {
                        self.vars.remove(&name);
                    }
                }
            }
            52 | 54 | 59 => {
                let Some(dst) = args.first().map(|o| self.value(o).text()).as_deref().and_then(var_of) else { return };
                let text = match num {
                    52 => args.get(1).map(|o| self.value(o).text()).unwrap_or_default(),
                    54 => {
                        // 取子串：按字节、从 0 数、起止都含（按脚本实际编码计算字节）。
                        let src = args.get(1).map(|o| self.value(o).text()).unwrap_or_default();
                        let from = args.get(2).map(|o| self.value(o).int()).unwrap_or(0).max(0) as usize;
                        let to = args.get(3).map(|o| self.value(o).int()).unwrap_or(0).max(0) as usize;
                        let cp = self.codepage;
                        let bytes = crate::text::encode(&src, cp).unwrap_or_else(|_| src.clone().into_bytes());
                        let part = bytes.get(from..to.saturating_add(1).min(bytes.len())).unwrap_or_default();
                        crate::text::decode(part, cp)
                    }
                    _ => {
                        let fmt = args.get(1).map(|o| self.value(o).text()).unwrap_or_default();
                        self.format(&fmt, args.get(2..).unwrap_or(&[]))
                    }
                };
                self.write(&dst, Value::Str(text));
            }
            58 => {
                if let (Some(Operand::Var(dst)), Some(a), Some(b)) = (args.first(), args.get(1), args.get(2)) {
                    let (a, b) = (self.value(a).text(), self.value(b).text());
                    // 新一代的第 4 个参数是 1 时只比较结尾的两个字节（按脚本实际编码计算字节）。
                    let tail = args.get(3).is_some_and(|o| self.value(o).int() == 1);
                    let cp = self.codepage;
                    let equal = if tail {
                        let end = |s: &str| {
                            let b = crate::text::encode(s, cp).unwrap_or_else(|_| s.as_bytes().to_vec());
                            b[b.len().saturating_sub(2)..].to_vec()
                        };
                        end(&a) == end(&b)
                    } else {
                        a == b
                    };
                    self.write(dst, Value::Int(equal as i64));
                }
            }
            _ => {
                if matches!(num, 0 | 2 | 6 | 9 | 12 | 14..=22) {
                    self.draw(num, args);
                }
                let args = args
                    .iter()
                    .map(|o| match o {
                        Operand::Op(_) | Operand::Empty => None,
                        other => Some(self.value(other)),
                    })
                    .collect();
                self.events.push(Event { num, args });
            }
        }
    }

    /// 从 `file` 的 `label` 开始执行，到最外层返回、脚本结束或步数用完为止。找不到标签返回 `false`。
    pub fn run(&mut self, file: &str, label: &str, max_steps: usize) -> bool {
        let lib = self.lib;
        let Some(mut prog) = lib.program(file) else { return false };
        let Some(&start) = prog.labels.get(&label.to_lowercase()) else { return false };
        let mut file = file.to_lowercase();
        let mut pc = start;
        let mut stack: Vec<(String, usize, Vec<bool>)> = Vec::new();
        // 上一个 如果 / 否则如果 走没走（给紧跟着的 否则 用），按块的嵌套深度记，每层调用各记各的。
        let mut taken: Vec<bool> = Vec::new();
        let mut steps = 0;
        loop {
            steps += 1;
            if steps > max_steps {
                self.timed_out = true;
                return true;
            }
            let Some(ins) = prog.code.get(pc) else {
                // 脚本到头：当成返回。
                match stack.pop() {
                    Some((f, at, t)) => {
                        taken = t;
                        let Some(p) = lib.program(&f) else { return true };
                        prog = p;
                        file = f;
                        pc = at;
                        continue;
                    }
                    None => return true,
                }
            };
            pc += 1;
            match ins {
                Ins::Label(_) | Ins::Speaker(_) => {}
                Ins::Assign { var, expr } => {
                    if let Some(v) = rpn(expr, &mut |o| Some(self.value(o))) {
                        self.write(var, v);
                    }
                }
                Ins::Open { kind, cond, end } => {
                    let depth = prog.depth[pc - 1] as usize;
                    if taken.len() <= depth {
                        taken.resize(depth + 1, false);
                    }
                    let enter = match kind {
                        BlockKind::If => self.cond(cond),
                        BlockKind::ElseIf => !taken[depth] && self.cond(cond),
                        BlockKind::Else => !taken[depth],
                        BlockKind::Loop => !self.cond(cond),
                        BlockKind::Other => true,
                    };
                    match kind {
                        BlockKind::If => taken[depth] = enter,
                        BlockKind::ElseIf | BlockKind::Else => taken[depth] |= enter,
                        _ => {}
                    }
                    if !enter {
                        pc = end.saturating_add(1);
                    }
                }
                Ins::Close { open } => {
                    if matches!(prog.code.get(*open), Some(Ins::Open { kind: BlockKind::Loop, .. })) {
                        pc = *open;
                    }
                }
                Ins::Break { end } => pc = end.saturating_add(1),
                Ins::Continue { open } => pc = *open,
                Ins::Cmd { num, args } => match num {
                    41 | 42 => {
                        let label = args.first().map(|o| self.value(o).text()).unwrap_or_default();
                        let target = match args.get(1).map(|o| self.value(o)) {
                            Some(Value::Str(s)) if !s.is_empty() => s.to_lowercase(),
                            _ => file.clone(),
                        };
                        let found = lib.program(&target).and_then(|p| Some((p, *p.labels.get(&label.to_lowercase())?)));
                        if let Some((p, at)) = found {
                            if *num == 42 {
                                if stack.len() >= 64 {
                                    self.timed_out = true;
                                    return true;
                                }
                                stack.push((file.clone(), pc, std::mem::take(&mut taken)));
                            }
                            prog = p;
                            file = target;
                            pc = at;
                        } else {
                            self.events.push(Event { num: *num, args: vec![Some(Value::Str(label)), Some(Value::Str(target))] });
                        }
                    }
                    43 => match stack.pop() {
                        Some((f, at, t)) => {
                            taken = t;
                            let Some(p) = lib.program(&f) else { return true };
                            prog = p;
                            file = f;
                            pc = at;
                        }
                        None => return true,
                    },
                    _ => self.command(*num, args),
                },
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lib(files: &[(&str, &str)]) -> HashMap<String, Program> {
        files.iter().map(|(n, s)| (n.to_lowercase(), Program::parse(s))).collect()
    }

    #[test]
    fn parses_statements() {
        let p =
            Program::parse("$Start\r\n_a[1]=_a,1,+,\r\n120,0(_a,0,=,){0(\"x(1)\",_t[2])}0;121,1{\r\n19(1,\\,_b)\r\n}1;\r\n&1\"msg(e)\"#name=v01\r\n124()\r\n");
        assert_eq!(p.labels["start"], 0);
        assert!(matches!(&p.code[1], Ins::Assign { var, expr } if var.name == "_a" && var.index.as_deref() == Some(&Operand::Int(1)) && expr.len() == 4));
        assert!(matches!(&p.code[2], Ins::Open { kind: BlockKind::If, end: 4, .. }));
        assert!(matches!(&p.code[3], Ins::Cmd { num: 0, args } if args[0] == Operand::Str("x(1)".into())));
        assert!(matches!(&p.code[5], Ins::Open { kind: BlockKind::Else, end: 7, .. }));
        assert!(matches!(&p.code[6], Ins::Cmd { num: 19, args } if args[1] == Operand::Op('\\')));
        assert_eq!(p.code[8], Ins::Speaker("name".into()));
        assert_eq!(p.code.len(), 10);
    }

    #[test]
    fn runs_routine() {
        let files = lib(&[
            ("def.dat", "$Def\n_FX[_CA]=452,\r\n_CA=1,\r\n@C=20,\r\n52(\"@File\",\"draw.dat\")\r\n"),
            (
                "draw.dat",
                "$Draw\n120,1(_T,0,=,){_T=@C,\r\n}1;\r\n_T[1]=_T,1,+,\r\n50(\"_s\",1)50(\"_f\",0)58(_f,_G,\"\")\r\n120,2(_f,0,=,){\r\n54(\"_s\",_G,0,3,__i)__i=0,\r\n123,3(__i,3,>,){\r\n__i=__i,1,+,\r\n120,4(__i,2,=,){\r\n124()}4;\r\n}3;\r\n59(\"_s\",\"%s%02du\",_s,__i,0,0,0)0(_s,_T[1])17(_T,1,_T[1],_FX[_CA],\\,0)}2;121,5{\r\n0(0,_T)}5;\r\n43()\r\n0(\"never\",1)\r\n",
            ),
            ("main.dat", "$Main\n52(\"_G\",\"chab13\")42(\"Draw\",@File)\r\n52(\"_G\",\"\")\r\n42(\"Draw\",\"DRAW.dat\")\r\n"),
        ]);
        let consts = Consts::new(files.values());
        assert_eq!(consts.get("@c", 0), Some(Value::Int(20)));
        assert_eq!(consts.get("_fx", 1), Some(Value::Int(452)));
        assert_eq!(consts.get("@file", 0), Some(Value::Str("draw.dat".into())));
        assert_eq!(consts.get("_g", 0), None);
        let mut m = Machine::new(&files, &consts);
        assert!(m.run("main.dat", "Main", 10_000));
        assert!(!m.timed_out);
        let got: Vec<(u32, Vec<Option<Value>>)> = m.events.iter().map(|e| (e.num, e.args.clone())).collect();
        let s = |t: &str| Some(Value::Str(t.into()));
        let n = |v: i64| Some(Value::Int(v));
        assert_eq!(got, [(0, vec![s("chab02u"), n(21)]), (17, vec![n(20), n(1), n(21), n(452), None, n(0)]), (0, vec![n(0), n(20)])]);
        assert!(!m.run("main.dat", "Nope", 10));
    }

    #[test]
    fn stops_on_endless_loop() {
        let files = lib(&[("a.dat", "$A\n123,1(0){\r\n_x=_x,1,+,\r\n}1;\r\n")]);
        let consts = Consts::new(files.values());
        let mut m = Machine::new(&files, &consts);
        assert!(m.run("a.dat", "a", 500));
        assert!(m.timed_out);
    }

    #[test]
    fn single_quote_dialogue_and_script_codepage_ops() {
        // 单引号正文 `&1'...'` 不吞后续指令。
        let p = Program::parse("$A\r\n&1'hello(0)'0(\"img\",1)\r\n");
        assert!(matches!(&p.code[1], Ins::Cmd { num: 0, .. }));
        // 命令 54/58 按脚本实际编码（GBK）算字节，不硬编码 CP932。
        let files = lib(&[("gbk.dat", "$A\n52(\"_s\",\"汉字测试\")54(\"_sub\",_s,0,3,_ok)58(_eq,_s,\"测试\",1)0(_sub,_eq)\r\n")]);
        let consts = Consts::new(files.values());
        let mut m = Machine::new(&files, &consts).with_codepage(Codepage::Gbk);
        assert!(m.run("gbk.dat", "A", 1000));
        assert_eq!(m.events, [Event { num: 0, args: vec![Some(Value::Str("汉字".into())), Some(Value::Int(1))] }]);
    }
}

#[cfg(test)]
#[path = "../test/command_names.rs"]
mod command_name_tests;
