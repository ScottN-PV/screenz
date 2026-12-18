use windows::core::{PCWSTR, w};
const TEST: bool = cfg!(feature = "setup-test");
pub const NAME: &str = if TEST { "Screenz Test" } else { "Screenz" };
pub const TITLE: PCWSTR = if TEST {
    w!("Screenz Test")
} else {
    w!("Screenz")
};
pub const APP: PCWSTR = if TEST {
    w!("Screenz.Test.Desktop")
} else {
    w!("Screenz.Screenz.Desktop")
};
pub const UNINSTALL_KEY: &str = if TEST {
    "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\Screenz.Test.Desktop_is1"
} else {
    "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\Screenz.Screenz.Desktop_is1"
};
pub const EDGE: PCWSTR = if TEST {
    w!("ScreenzTestEdge")
} else {
    w!("ScreenzEdge")
};
pub const HISTORY: PCWSTR = if TEST {
    w!("ScreenzTestHistory")
} else {
    w!("ScreenzHistory")
};
pub const SETTINGS: PCWSTR = if TEST {
    w!("ScreenzTestSettings")
} else {
    w!("ScreenzSettings")
};
pub const WELCOME: PCWSTR = if TEST {
    w!("ScreenzTestWelcome")
} else {
    w!("ScreenzWelcome")
};
pub const INSTANCE: PCWSTR = if TEST {
    w!("Local\\ScreenzTest.Region")
} else {
    w!("Local\\Screenz.Region")
};
pub const UPDATE_MUTEX: PCWSTR = if TEST {
    w!("Local\\ScreenzTest.UpdateApply")
} else {
    w!("Local\\Screenz.UpdateApply")
};
