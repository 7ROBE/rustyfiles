//! Media/document properties from the Windows property system (duration, resolution, frame
//! rate, bitrate, camera…), formatted by Windows itself (localized). Blocking: off the UI thread.

mod source;

use std::path::Path;

use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Storage::EnhancedStorage::*;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::PropertiesSystem::{
    GPS_BESTEFFORT, GPS_OPENSLOWITEM, IPropertyStore, PDFF_DEFAULT, PSFormatForDisplayAlloc,
    SHGetPropertyStoreFromParsingName,
};
use windows::core::PCWSTR;

use crate::shell::ensure_com;
use crate::wide::wide;

/// (label, key) pairs shown in the preview pane, in display order.
fn wanted() -> Vec<(&'static str, PROPERTYKEY)> {
    vec![
        ("Süre", PKEY_Media_Duration),
        ("Çözünürlük", PKEY_Video_FrameWidth), // merged with height below
        ("Kare hızı", PKEY_Video_FrameRate),
        ("Video bit hızı", PKEY_Video_EncodingBitrate),
        ("Toplam bit hızı", PKEY_Video_TotalBitrate),
        ("Ses bit hızı", PKEY_Audio_EncodingBitrate),
        ("Örnekleme", PKEY_Audio_SampleRate),
        ("Kanal", PKEY_Audio_ChannelCount),
        ("Boyutlar", PKEY_Image_Dimensions),
        ("Bit derinliği", PKEY_Image_BitDepth),
        ("Kamera", PKEY_Photo_CameraModel),
        ("Çekim tarihi", PKEY_Photo_DateTaken),
        ("Sanatçı", PKEY_Music_Artist),
        ("Albüm", PKEY_Music_AlbumTitle),
        ("Yıl", PKEY_Media_Year),
        ("Başlık", PKEY_Title),
        ("Sayfa", PKEY_Document_PageCount),
        ("Yazar", PKEY_Author),
        // a picture's (or document's) comment, as Explorer's Details show it (discussion 926)
        ("Yorumlar", PKEY_Comment),
    ]
}

fn display(store: &IPropertyStore, key: &PROPERTYKEY) -> Option<String> {
    unsafe {
        let pv = store.GetValue(key).ok()?;
        let s = PSFormatForDisplayAlloc(key, &pv, PDFF_DEFAULT).ok()?;
        let out = s.to_string().ok();
        CoTaskMemFree(Some(s.0 as *const _));
        out.map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
    }
}

/// Returns non-empty properties as (label, value).
pub fn media_props(path: &Path) -> Vec<(&'static str, String)> {
    ensure_com();
    let w = wide(path);
    // BESTEFFORT: don't force slow handlers to fully parse; never hydrates cloud files by itself
    let store: Option<IPropertyStore> =
        unsafe { SHGetPropertyStoreFromParsingName(PCWSTR(w.as_ptr()), None, GPS_BESTEFFORT | GPS_OPENSLOWITEM) }.ok();
    let ext = rf_convert::ext_of(path);
    let source = source::read(path, &ext).unwrap_or_default();
    let property = |key: &PROPERTYKEY| display(store.as_ref()?, key);
    let mut out = Vec::new();
    for (label, key) in wanted() {
        if key == PKEY_Image_Dimensions {
            if let Some((w, h)) = source.dimensions {
                out.push((label, format!("{w} × {h}")));
                continue;
            }
            if ext == "dng" { continue; }
        }
        // Shell bit counts can describe a decoded buffer or a RAW thumbnail.
        if key == PKEY_Image_BitDepth && (rf_convert::is_picture(&ext) || matches!(ext.as_str(), "psb" | "apng" | "hif")) {
            if let Some(bits) = source.depth {
                let label = if source.float { "Kanal başına bit (kayan nokta)" } else { "Kanal başına bit" };
                out.push((label, bits.to_string()));
            }
            continue;
        }
        if key == PKEY_Video_FrameWidth {
            if let (Some(wd), Some(h)) = (property(&PKEY_Video_FrameWidth), property(&PKEY_Video_FrameHeight)) {
                out.push((label, format!("{wd} × {h}")));
            }
            continue;
        }
        if let Some(v) = property(&key) {
            out.push((label, v));
        }
    }
    out
}

/// The descriptive fields a user may write (Explorer's Details tab: Description & Media).
/// `tags`, `authors`, and `artists` are lists, written `"a; b"`. `rating` is `0..=5` stars.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Editable {
    pub title: String,
    pub subject: String,
    pub tags: String,
    pub comment: String,
    pub authors: String,
    pub rating: u8,
    pub copyright: String,
    pub artists: String,
    pub album: String,
    pub year: String,
    /// True when the file's property handler allows writing audio/media tags (artists/album/year).
    pub has_music: bool,
}

/// Maps Windows' canonical `System.Rating` 0..=99 value to 0..=5 stars. Pure.
pub fn stars_from_rating(raw: u32) -> u8 {
    match raw {
        0 => 0,
        1..=12 => 1,
        13..=37 => 2,
        38..=62 => 3,
        63..=87 => 4,
        _ => 5,
    }
}

/// Maps 0..=5 stars to Windows' canonical `System.Rating` value (0, 1, 25, 50, 75, 99). Pure.
pub fn rating_from_stars(stars: u8) -> u32 {
    match stars {
        0 => 0,
        1 => 1,
        2 => 25,
        3 => 50,
        4 => 75,
        _ => 99,
    }
}

fn editable_text_keys() -> [PROPERTYKEY; 9] {
    [
        PKEY_Title,
        PKEY_Subject,
        PKEY_Keywords,
        PKEY_Comment,
        PKEY_Author,
        PKEY_Copyright,
        PKEY_Music_Artist,
        PKEY_Music_AlbumTitle,
        PKEY_Media_Year,
    ]
}

fn read_rating(store: &IPropertyStore) -> u8 {
    use windows::Win32::System::Com::StructuredStorage::PropVariantToUInt32;
    let Ok(pv) = (unsafe { store.GetValue(&PKEY_Rating) }) else { return 0 };
    let raw = unsafe { PropVariantToUInt32(&pv) }.unwrap_or(0);
    stars_from_rating(raw)
}

/// The fields as they are now; None when the file's type has no properties that can be
/// written (most types: only those with a property handler of their own, such as JPEG, MP3,
/// MP4, Office documents) or the file can't be opened for writing.
pub fn editable(path: &Path) -> Option<Editable> {
    use windows::Win32::UI::Shell::PropertiesSystem::{GPS_READWRITE, IPropertyStoreCapabilities};
    use windows::core::Interface;
    crate::fileops::refuse_look_alike(path).ok()?;
    ensure_com();
    let w = wide(path);
    let store: IPropertyStore = unsafe { SHGetPropertyStoreFromParsingName(PCWSTR(w.as_ptr()), None, GPS_READWRITE) }.ok()?;
    let caps: IPropertyStoreCapabilities = store.cast().ok()?;
    // (S_OK = writable; S_FALSE and errors are not)
    let writable = |k: &PROPERTYKEY| unsafe { caps.IsPropertyWritable(k) }.is_ok();
    let keys = editable_text_keys();
    if !keys.iter().any(writable) && !writable(&PKEY_Rating) {
        return None;
    }
    let has_music = [PKEY_Music_Artist, PKEY_Music_AlbumTitle, PKEY_Media_Year].iter().any(writable);
    let get = |k: &PROPERTYKEY| display(&store, k).unwrap_or_default();
    Some(Editable {
        title: get(&keys[0]),
        subject: get(&keys[1]),
        tags: get(&keys[2]),
        comment: get(&keys[3]),
        authors: get(&keys[4]),
        rating: read_rating(&store),
        copyright: get(&keys[5]),
        artists: get(&keys[6]),
        album: get(&keys[7]),
        year: get(&keys[8]),
        has_music,
    })
}

/// Writes the fields of `new` that differ from `old` into the file. An empty text removes the
/// property; `rating == 0` removes the rating.
pub fn set_editable(path: &Path, old: &Editable, new: &Editable) -> anyhow::Result<()> {
    use windows::Win32::System::Com::StructuredStorage::{InitPropVariantFromStringAsVector, PROPVARIANT};
    use windows::Win32::UI::Shell::PropertiesSystem::{GPS_READWRITE, PSCoerceToCanonicalValue};
    crate::fileops::refuse_look_alike(path)?;
    ensure_com();
    let w = wide(path);
    let store: IPropertyStore = unsafe { SHGetPropertyStoreFromParsingName(PCWSTR(w.as_ptr()), None, GPS_READWRITE) }?;
    let pairs = [
        (&old.title, &new.title),
        (&old.subject, &new.subject),
        (&old.tags, &new.tags),
        (&old.comment, &new.comment),
        (&old.authors, &new.authors),
        (&old.copyright, &new.copyright),
        (&old.artists, &new.artists),
        (&old.album, &new.album),
        (&old.year, &new.year),
    ];
    let mut changed = false;
    for (key, (was, now)) in editable_text_keys().iter().zip(pairs) {
        if was == now {
            continue;
        }
        let text = now.trim();
        let mut pv = if text.is_empty() {
            PROPVARIANT::default()
        } else {
            // "a; b" as a list of strings; coerced to the property's canonical type below.
            let wt = wide(text);
            unsafe { InitPropVariantFromStringAsVector(PCWSTR(wt.as_ptr())) }?
        };
        if !text.is_empty() {
            unsafe { PSCoerceToCanonicalValue(key, &mut pv) }?;
        }
        unsafe { store.SetValue(key, &pv) }?;
        changed = true;
    }
    if old.rating != new.rating {
        let val = rating_from_stars(new.rating);
        let pv = if val == 0 {
            PROPVARIANT::default()
        } else {
            let wt = wide(&val.to_string());
            let mut p = unsafe { InitPropVariantFromStringAsVector(PCWSTR(wt.as_ptr())) }?;
            unsafe { PSCoerceToCanonicalValue(&PKEY_Rating, &mut p) }?;
            p
        };
        unsafe { store.SetValue(&PKEY_Rating, &pv) }?;
        changed = true;
    }
    if changed {
        unsafe { store.Commit() }?;
    }
    Ok(())
}

/// Clears all writable descriptive & personal metadata properties from `path` (equivalent to
/// Explorer's "Remove Properties and Personal Information").
pub fn clear_editable(path: &Path) -> anyhow::Result<()> {
    let Some(cur) = editable(path) else { return Ok(()) };
    let empty = Editable { has_music: cur.has_music, ..Default::default() };
    set_editable(path, &cur, &empty)
}

#[cfg(test)]
mod tests {
    /// A JPEG's title, tags, comment, copyright, and star rating are written, read back, and cleared cleanly.
    #[test]
    fn descriptive_fields_are_written_into_the_file() {
        use super::{Editable, clear_editable, editable, rating_from_stars, set_editable, stars_from_rating};
        for s in 0..=5u8 {
            assert_eq!(stars_from_rating(rating_from_stars(s)), s);
        }
        let dir = std::env::temp_dir().join(format!("rf-props-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let jpg = dir.join("a.jpg");
        image::RgbImage::from_pixel(8, 8, image::Rgb([200, 80, 20])).save(&jpg).unwrap();
        let was = editable(&jpg).expect("a JPEG has writable properties");
        assert_eq!(was, Editable { has_music: was.has_music, ..Default::default() });
        let new = Editable {
            title: "Gün batımı".into(),
            tags: "tatil; deniz".into(),
            comment: "ilk deneme".into(),
            copyright: "2026 Test".into(),
            rating: 4,
            has_music: was.has_music,
            ..Default::default()
        };
        set_editable(&jpg, &was, &new).unwrap();
        let now = editable(&jpg).unwrap();
        assert_eq!((now.title.as_str(), now.tags.as_str(), now.comment.as_str(), now.copyright.as_str(), now.rating), ("Gün batımı", "tatil; deniz", "ilk deneme", "2026 Test", 4));
        // an emptied field is removed; the others stay
        set_editable(&jpg, &now, &Editable { title: String::new(), ..now.clone() }).unwrap();
        let last = editable(&jpg).unwrap();
        assert_eq!((last.title.as_str(), last.tags.as_str(), last.rating), ("", "tatil; deniz", 4));
        // clear_editable removes all personal metadata cleanly
        clear_editable(&jpg).unwrap();
        let cleared = editable(&jpg).unwrap();
        assert_eq!((cleared.tags.as_str(), cleared.comment.as_str(), cleared.copyright.as_str(), cleared.rating), ("", "", "", 0));
        // still a picture
        assert_eq!(image::image_dimensions(&jpg).unwrap(), (8, 8));
        let txt = dir.join("a.txt");
        std::fs::write(&txt, b"x").unwrap();
        assert_eq!(editable(&txt), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn image_dimensions() {
        let jpg = std::fs::read_dir(r"C:\Windows\Web\Wallpaper\Windows")
            .ok()
            .and_then(|mut d| d.find_map(|e| e.ok().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "jpg"))));
        if let Some(p) = jpg {
            let props = super::media_props(&p);
            assert!(props.iter().any(|(l, _)| *l == "Boyutlar"), "{props:?}");
        }
    }
}
