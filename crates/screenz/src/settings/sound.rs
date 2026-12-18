use super::*;
pub fn draw(p: &mut Page, c: &Config) {
    p.subtitle = "Plays after the copy is complete.";
    p.row("Capture sound", "", 76, None);
    let s = c.sound;
    p.choices(&[
        (Tone(Sound::Pop), "Pop", 50, s == Sound::Pop),
        (Tone(Sound::Tick), "Tick", 50, s == Sound::Tick),
        (Tone(Sound::Blip), "Blip", 50, s == Sound::Blip),
        (Tone(Sound::Glass), "Glass", 57, s == Sound::Glass),
        (Tone(Sound::Off), "Off", 48, s == Sound::Off),
    ]);
    p.row("Volume", "", 72, None);
    p.choices(&[
        (Volume(-5), "−", 34, false),
        (Volume(0), &format!("{} %", c.sound_volume), 68, true),
        (Volume(5), "+", 34, false),
    ]);
}
