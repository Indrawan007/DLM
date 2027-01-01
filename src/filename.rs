//! Penamaan berkas: nama dari server/URL/halaman menjadi nama file aman.
//!
//! Dipisah dari `download.rs` (audit M-01). Semua fungsi di sini murni
//! (string masuk, string keluar) dan tidak menyentuh jaringan maupun disk,
//! supaya aturan anti-traversal dan anti-jebakan nama bisa diuji tanpa
//! server tiruan. `download.rs` mengekspornya kembali lewat `pub(crate) use`,
//! jadi jalur `crate::download::extract_filename` dkk. tidak berubah.

/// Panjang maksimum nama berkas usulan dari ekstensi browser, dalam byte.
///
/// Jauh lebih kecil daripada `MAX_COOKIE_LEN`, dan memang tidak perlu besar:
/// ini calon nama berkas, dan batas kebanyakan filesystem adalah 255 byte per
/// komponen nama. `truncate_filename` nanti memotongnya lagi ke 200 byte.
pub const MAX_HINT_LEN: usize = 256;

/// Nama berkas usulan dari halaman tempat unduhan berasal.
///
/// URL video hasil CDN sering tidak mengandung nama yang berarti
/// (`https://cdn.example.com/a1b2c3d4?token=…` → `a1b2c3d4`), sementara judul
/// halaman tempat video itu diputar justru deskriptif. Ekstensi browser
/// mengirim judul tersebut sebagai usulan, dan DLM memakainya HANYA kalau
/// server tidak menyebut nama sendiri lewat `Content-Disposition`.
///
/// Dibungkus tipe sendiri supaya nilainya tidak mungkin masuk ke jalur
/// penamaan berkas tanpa lewat [`FilenameHint::parse`]:
///
/// - Karakter kontrol ditolak **sebelum** trim, meniru `Cookie::for_url`.
///   Protokol socket DLM satu baris per request, jadi CR/LF di dalam field apa
///   pun memecah satu request menjadi dua dan membuka jalan menyuntik URL lain
///   ke antrian.
/// - Isinya disaring `sanitize_filename`, yang mengambil komponen terakhir
///   saja: `../../.bashrc` dari halaman jahat menjadi `.bashrc`, bukan path
///   yang keluar dari `download_dir`.
/// - Sengaja **tidak** diperlakukan sebagai nama otoritatif. Flag
///   `filename_from_content_disposition` / `filename_from_url_query` di
///   `FileInfo` menentukan apakah probe boleh berhenti di HEAD dan apakah
///   `Accept-Ranges` hasilnya bisa dipercaya — usulan dari halaman tidak
///   memberi informasi itu, jadi hint tidak boleh menyalakan keduanya.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilenameHint(String);

impl FilenameHint {
    /// Bangun hint dari nilai mentah kiriman browser.
    ///
    /// Mengembalikan `None` kalau cacat. Hint yang cacat DIBUANG tanpa membuat
    /// seluruh request ditolak — sama seperti perlakuan `referer` dan `cookie`
    /// di `server::parse_request`: unduhannya sendiri tetap sah.
    pub fn parse(raw: &str) -> Option<Self> {
        if raw.chars().any(|character| character.is_control()) {
            return None;
        }
        if raw.len() > MAX_HINT_LEN {
            return None;
        }
        Some(Self(sanitize_filename(raw)?))
    }

    /// Nama berkas usulan, sudah tersanitasi.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Hint ditambah ekstensi dari nama turunan URL, kalau hint tidak punya.
    ///
    /// Judul halaman hampir tidak pernah mengandung ekstensi, dan berkas video
    /// tanpa `.mp4` tidak dikenali pemutar maupun file manager — hasilnya
    /// terasa seperti bug walau isinya benar. Ekstensi hanya ditambahkan kalau
    /// hint memang tidak punya DAN nama fallback punya yang masuk akal.
    pub fn with_extension_from(&self, fallback: &str) -> String {
        if extension_of(&self.0).is_some() {
            return self.0.clone();
        }
        match extension_of(fallback) {
            Some(ext) => truncate_filename(&format!("{}{}", self.0, ext)),
            None => self.0.clone(),
        }
    }
}

/// Ekstensi berkas di ujung nama, kalau ada dan masuk akal.
///
/// Sengaja ketat. Judul halaman bisa mengandung titik di tengah kalimat
/// ("Versi 2. Sekarang lebih cepat!"), dan tanpa aturan ini potongan "Versi 2."
/// akan diperlakukan sebagai nama yang sudah berekstensi. Syaratnya: titik
/// bukan karakter pertama (`.bashrc` adalah nama, bukan ekstensi), sisanya
/// pendek, dan seluruhnya alfanumerik ASCII.
fn extension_of(name: &str) -> Option<&str> {
    let position = name.rfind('.')?;
    if position == 0 {
        return None;
    }
    let ext = &name[position..];
    // Satu titik + 1..=10 karakter ekstensi.
    if ext.len() < 2 || ext.len() > 11 {
        return None;
    }
    if ext[1..]
        .chars()
        .all(|character| character.is_ascii_alphanumeric())
    {
        Some(ext)
    } else {
        None
    }
}

pub(crate) fn content_disposition_filename(header: &str) -> Option<String> {
    let mut regular_filename = None;
    let mut extended_filename = None;

    for parameter in split_content_disposition_parameters(header)
        .into_iter()
        .skip(1)
    {
        let Some((key, value)) = parameter.split_once('=') else {
            continue;
        };
        match key.trim().to_ascii_lowercase().as_str() {
            "filename*" => {
                extended_filename = unquote_header_value(value).and_then(decode_extended_filename);
            }
            "filename" => {
                regular_filename = unquote_header_value(value);
            }
            _ => {}
        }
    }

    extended_filename
        .or(regular_filename)
        .and_then(|filename| sanitize_filename(&filename))
}

fn split_content_disposition_parameters(header: &str) -> Vec<&str> {
    let mut parameters = Vec::new();
    let mut start = 0;
    let mut in_quotes = false;
    let mut escaped = false;

    for (index, character) in header.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match character {
            '\\' if in_quotes => escaped = true,
            '"' => in_quotes = !in_quotes,
            ';' if !in_quotes => {
                parameters.push(header[start..index].trim());
                start = index + character.len_utf8();
            }
            _ => {}
        }
    }
    parameters.push(header[start..].trim());
    parameters
}

fn unquote_header_value(value: &str) -> Option<String> {
    let value = value.trim();
    if !value.starts_with('"') && !value.ends_with('"') {
        return Some(value.to_string());
    }
    if value.len() < 2 || !value.starts_with('"') || !value.ends_with('"') {
        return None;
    }

    let mut result = String::new();
    let mut escaped = false;
    for character in value[1..value.len() - 1].chars() {
        if escaped {
            result.push(character);
            escaped = false;
        } else if character == '\\' {
            escaped = true;
        } else {
            result.push(character);
        }
    }
    if escaped {
        None
    } else {
        Some(result)
    }
}

fn decode_extended_filename(value: String) -> Option<String> {
    let (charset, value) = value.split_once('\'')?;
    let (_, encoded_filename) = value.split_once('\'')?;
    let decoded = percent_decode(encoded_filename)?;

    match charset.trim().to_ascii_lowercase().as_str() {
        "utf-8" => String::from_utf8(decoded).ok(),
        "us-ascii" => String::from_utf8(decoded).ok().filter(|s| s.is_ascii()),
        "iso-8859-1" => Some(decoded.into_iter().map(char::from).collect()),
        _ => None,
    }
}

fn percent_decode(value: &str) -> Option<Vec<u8>> {
    fn hex_value(byte: u8) -> Option<u8> {
        match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            b'A'..=b'F' => Some(byte - b'A' + 10),
            _ => None,
        }
    }

    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            if index + 2 >= bytes.len() {
                return None;
            }
            let high = hex_value(bytes[index + 1])?;
            let low = hex_value(bytes[index + 2])?;
            decoded.push((high << 4) | low);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    Some(decoded)
}

pub(crate) fn sanitize_filename(filename: &str) -> Option<String> {
    let leaf = filename.trim().rsplit(['/', '\\']).next()?.trim();
    let safe: String = leaf
        .chars()
        .filter(|character| !character.is_control())
        .collect();
    let safe = safe.trim();
    if safe.is_empty() || safe == "." || safe == ".." {
        None
    } else {
        Some(truncate_filename(safe))
    }
}

/// Batas kebanyakan filesystem adalah 255 byte per komponen nama. Nama
/// dari Content-Disposition/URL bisa jauh lebih panjang dan membuat
/// pembuatan file gagal ENAMETOOLONG — unduhan pasti error sebelum mulai.
/// Potong ke 200 byte (sisanya memberi ruang untuk suffix `.part.N` /
/// ` (1)`), mempertahankan ekstensi dan batas karakter UTF-8.
fn truncate_filename(name: &str) -> String {
    const MAX_FILENAME_BYTES: usize = 200;
    if name.len() <= MAX_FILENAME_BYTES {
        return name.to_string();
    }
    let (stem, ext) = match name.rfind('.') {
        Some(pos) if pos > 0 && name.len() - pos <= 21 => (&name[..pos], &name[pos..]),
        _ => (name, ""),
    };
    let budget = MAX_FILENAME_BYTES - ext.len();
    let mut end = budget.min(stem.len());
    while end > 0 && !stem.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{}", &stem[..end], ext)
}

pub(crate) fn extract_filename(url: &str) -> (String, bool) {
    let parsed = url::Url::parse(url).ok();
    let query_filename = parsed.as_ref().and_then(|parsed| {
        parsed.query_pairs().find_map(|(key, value)| {
            if key.eq_ignore_ascii_case("filename") || key.eq_ignore_ascii_case("file_name") {
                sanitize_filename(value.as_ref())
            } else {
                None
            }
        })
    });
    if let Some(filename) = query_filename {
        return (filename, true);
    }

    let path_filename = parsed.and_then(|parsed| {
        let encoded = parsed.path_segments()?.next_back()?.to_string();
        let decoded = percent_decode(&encoded)
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .unwrap_or(encoded);
        sanitize_filename(&decoded)
    });

    (
        path_filename.unwrap_or_else(|| "download".to_string()),
        false,
    )
}
