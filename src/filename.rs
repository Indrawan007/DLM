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
                // Sebagian server menulis nama ber-URL-encoding di parameter
                // lama (`filename="Laporan%20Akhir.pdf"`). Tanpa dekode, berkas
                // tersimpan dengan `%20` di dalam namanya.
                regular_filename =
                    unquote_header_value(value).map(|raw| percent_decoded_name(&raw));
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

/// Dekode nama yang ditulis ber-URL-encoding di parameter `filename` lama.
///
/// Nilai yang bukan percent-encoding sah (`100%.zip`, `laporan 50%`) tetap
/// dikembalikan apa adanya: satu `%` yang tidak diikuti dua digit hex bukan
/// alasan untuk mengubah nama berkas.
fn percent_decoded_name(raw: &str) -> String {
    if !raw.contains('%') {
        return raw.to_string();
    }
    let Some(decoded) = percent_decode(raw).and_then(|bytes| String::from_utf8(bytes).ok()) else {
        return raw.to_string();
    };
    if decoded.chars().any(char::is_control) {
        raw.to_string()
    } else {
        decoded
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

// ═══════════════════════════════════════════
//  URUTAN PILIHAN NAMA
// ═══════════════════════════════════════════

/// Nama berkas cadangan saat tidak ada satu pun sumber nama yang bisa dipakai.
///
/// Dipakai juga oleh `download.rs` untuk hasil stream yang manifestnya tidak
/// punya turunan berarti, supaya semua jalur menyebut nama yang sama untuk
/// kasus yang sama.
pub(crate) const FALLBACK_FILENAME: &str = "download";

/// Kunci query yang MENYATAKAN dirinya sebagai nama berkas.
///
/// Nilainya dipakai apa adanya (sesudah sanitasi) dan boleh mengalahkan nama
/// dari path: `…/8f72ab9c?filename=video%20final.mp4` memang menyebut nama
/// yang sebenarnya, sedangkan path-nya hanya ID.
const EXPLICIT_QUERY_KEYS: &[&str] = &["filename", "file_name", "file-name"];

/// Kunci query yang lazim dipakai situs sebagai nama berkas, tetapi tidak
/// selalu begitu (`?name=John` pada URL yang path-nya `report.pdf`).
///
/// Karena itu nilainya hanya menang kalau path tidak menyebut nama berkas yang
/// masuk akal, dan nilainya harus memuat huruf — `?download=1` bukan nama.
const LOOSE_QUERY_KEYS: &[&str] = &["file", "name", "download", "unduh"];

/// Kata yang dipakai situs untuk menyebut ENDPOINT, bukan isi berkas.
///
/// Daftar ini tidak dipakai untuk menolak unduhan, hanya untuk memutuskan nama:
/// `…/download?file=video.mp4` lebih baik menjadi `video.mp4` daripada
/// `download`, dan `…/film/index.m3u8` lebih baik menjadi `film.mp4` daripada
/// `index.mp4`.
const GENERIC_STEMS: &[&str] = &[
    "download",
    "downloads",
    "unduh",
    "unduhan",
    "dl",
    "get",
    "getfile",
    "get_file",
    "file",
    "files",
    "fetch",
    "attachment",
    "attach",
    "index",
    "default",
    "redirect",
    "stream",
    "media",
    "api",
    "open",
    "view",
    "watch",
    "play",
    "save",
    "export",
    "sendfile",
    "send_file",
    "serve",
    "master",
    "playlist",
    "manifest",
    "chunklist",
    "hls",
    "dash",
    "vod",
];

/// Ekstensi skrip sisi server: `download.php` menyebut teknologinya, bukan isi
/// berkasnya. Ekstensi seperti ini dibuang dari nama generik.
///
/// `.html`/`.htm` sengaja tidak termasuk: berkas HTML yang benar-benar hendak
/// diunduh tidak boleh kehilangan namanya.
const SCRIPT_EXTENSIONS: &[&str] = &[
    ".php", ".phtml", ".asp", ".aspx", ".jsp", ".jspx", ".cgi", ".pl", ".do", ".action",
];

/// Pecah nama menjadi (stem, ekstensi beserta titiknya).
fn split_name(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(position) if position > 0 => (&name[..position], &name[position..]),
        _ => (name, ""),
    }
}

/// True kalau stem ini hanya menyebut endpoint (`download`, `index`, `get`).
pub(crate) fn is_generic_stem(stem: &str) -> bool {
    GENERIC_STEMS
        .iter()
        .any(|generic| stem.eq_ignore_ascii_case(generic))
}

/// True kalau nama ini hanya menyebut endpoint (`download.php`, `index`, `get`).
///
/// `download.mp4` TIDAK generik: ekstensinya menyebut isi berkas, jadi nama
/// yang diberikan server tetap dipakai apa adanya.
fn is_generic_name(name: &str) -> bool {
    let (stem, extension) = split_name(name);
    if !is_generic_stem(stem) {
        return false;
    }
    extension.is_empty()
        || SCRIPT_EXTENSIONS
            .iter()
            .any(|script| extension.eq_ignore_ascii_case(script))
}

/// Buang ekstensi skrip dari nama generik: `download.php` → `download`.
///
/// Ekstensi pengganti datang dari `Content-Type` (lihat
/// [`with_content_type_extension`]), jadi hasilnya `download.pdf`, bukan
/// `download.php`.
fn strip_script_extension(name: &str) -> String {
    let (stem, extension) = split_name(name);
    if !extension.is_empty()
        && SCRIPT_EXTENSIONS
            .iter()
            .any(|script| extension.eq_ignore_ascii_case(script))
    {
        stem.to_string()
    } else {
        name.to_string()
    }
}

/// Nama yang menyebut isi berkas: bukan endpoint, dan ekstensinya jelas.
fn looks_like_file_name(name: &str) -> bool {
    extension_of(name).is_some() && !is_generic_name(name)
}

/// Nama direktori yang masuk akal dipakai sebagai nama berkas.
///
/// Menolak kata generik (`files`, `hls`), deretan angka (`…/files/12345/`), dan
/// nama satu-dua huruf (`p`, `v`) yang hampir selalu shard CDN, bukan judul.
fn is_meaningful_directory_name(name: &str) -> bool {
    !is_generic_name(name)
        && name.chars().count() >= 3
        && !name.chars().all(|character| character.is_ascii_digit())
}

/// Nama dari query URL, kalau ada yang bisa dipakai.
///
/// `require_letter` menolak nilai yang jelas bukan nama berkas (`?download=1`,
/// `?file=2`). Tanpa itu, URL yang path-nya tidak punya nama akan tersimpan
/// sebagai berkas bernama `1`.
fn query_filename(parsed: &url::Url, keys: &[&str], require_letter: bool) -> Option<String> {
    parsed.query_pairs().find_map(|(key, value)| {
        if !keys.iter().any(|wanted| key.eq_ignore_ascii_case(wanted)) {
            return None;
        }
        if require_letter && !value.chars().any(char::is_alphabetic) {
            return None;
        }
        sanitize_filename(value.as_ref())
    })
}

/// Segmen path terakhir yang bisa jadi nama berkas.
///
/// URL berakhiran `/` (`…/videos/clip/`) tetap punya calon nama di segmen
/// sebelumnya, tetapi calon seperti itu hanya dipakai kalau masuk akal: segmen
/// induk sering hanya ID (`…/files/12345/`) atau kata umum (`…/files/`), dan
/// menamai unduhan `12345` tidak lebih baik daripada `download`.
fn path_filename(url: &str) -> Option<(String, bool)> {
    let parsed = url::Url::parse(url).ok()?;
    let segments: Vec<String> = parsed.path_segments()?.map(str::to_string).collect();

    let mut from_parent = false;
    for segment in segments.iter().rev() {
        if segment.trim().is_empty() {
            from_parent = true;
            continue;
        }
        let decoded = percent_decode(segment)
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .unwrap_or_else(|| segment.clone());
        let Some(name) = sanitize_filename(&decoded) else {
            from_parent = true;
            continue;
        };
        if from_parent && !is_meaningful_directory_name(&name) {
            return None;
        }
        return Some((name, from_parent));
    }
    None
}

/// Nama direktori induk dari sebuah URL berkas, kalau ada dan berarti.
///
/// Dipakai penamaan hasil stream HLS: manifest sering bernama `index.m3u8`,
/// `master.m3u8`, atau `playlist.m3u8`, dan menyebut hasilnya `index.mp4`
/// tidak membantu siapa pun.
pub(crate) fn parent_directory_name(url: &str) -> Option<String> {
    let parsed = url::Url::parse(url).ok()?;
    let segments: Vec<&str> = parsed
        .path_segments()?
        .filter(|segment| !segment.trim().is_empty())
        .collect();
    if segments.len() < 2 {
        return None;
    }
    let parent = segments[segments.len() - 2];
    let decoded = percent_decode(parent)
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .unwrap_or_else(|| parent.to_string());
    let name = sanitize_filename(&decoded)?;
    if !is_meaningful_directory_name(&name) {
        return None;
    }
    Some(name)
}

/// Nama berkas dari sebuah URL: (nama, berasal_dari_query).
///
/// Urutannya, dari yang paling otoritatif:
///
/// 1. `?filename=`/`?file_name=` — menyatakan dirinya sebagai nama berkas.
/// 2. Segmen path terakhir yang benar-benar menyebut nama berkas.
/// 3. `?file=`/`?name=`/`?download=`/`?unduh=` — hanya kalau path tidak lebih
///    baik, dan nilainya memuat huruf.
/// 4. Segmen path apa pun yang tersisa (nama generik dibuang ekstensi
///    skripnya, ekstensinya nanti dipinjam dari `Content-Type`).
/// 5. [`FALLBACK_FILENAME`].
///
/// Flag kedua menyala hanya kalau namanya berasal dari query, karena
/// `download.rs` memakainya untuk memutuskan apakah nama ini boleh mengalahkan
/// nama yang sudah dimiliki sebuah task saat retry.
pub(crate) fn extract_filename(url: &str) -> (String, bool) {
    let parsed = url::Url::parse(url).ok();

    if let Some(name) = parsed
        .as_ref()
        .and_then(|parsed| query_filename(parsed, EXPLICIT_QUERY_KEYS, false))
    {
        return (name, true);
    }

    let path = path_filename(url);
    let loose = parsed
        .as_ref()
        .and_then(|parsed| query_filename(parsed, LOOSE_QUERY_KEYS, true));

    // Path yang benar-benar menyebut nama berkas mengalahkan query yang lemah,
    // sebaliknya query yang lemah mengalahkan endpoint (`…/download?file=x.zip`).
    if let Some(name) = path
        .as_ref()
        .map(|(name, _)| name.as_str())
        .filter(|name| looks_like_file_name(name))
    {
        return (name.to_string(), false);
    }
    if let Some(name) = loose {
        return (name, true);
    }
    match path {
        Some((name, _)) => (strip_script_extension(&name), false),
        None => (FALLBACK_FILENAME.to_string(), false),
    }
}

/// Ekstensi yang bisa dipastikan dari `Content-Type`.
///
/// Hanya untuk jenis yang tidak ambigu. `text/html`, `application/json`, dan
/// `application/octet-stream` sengaja TIDAK dipetakan: ketiganya lebih sering
/// berarti "ini bukan berkas yang Anda kira" (halaman login, respons API,
/// lampiran tanpa tipe) daripada isi yang bisa dinamai.
pub(crate) fn extension_for_content_type(content_type: &str) -> Option<&'static str> {
    let essence = content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    Some(match essence.as_str() {
        "application/pdf" => ".pdf",
        "application/zip" | "application/x-zip-compressed" => ".zip",
        "application/x-7z-compressed" => ".7z",
        "application/x-rar-compressed" | "application/vnd.rar" => ".rar",
        "application/x-tar" => ".tar",
        "application/gzip" | "application/x-gzip" => ".gz",
        "application/x-xz" => ".xz",
        "application/zstd" => ".zst",
        "application/x-bzip2" => ".bz2",
        "application/x-iso9660-image" => ".iso",
        "application/epub+zip" => ".epub",
        "application/vnd.android.package-archive" => ".apk",
        "application/vnd.debian.binary-package" | "application/x-debian-package" => ".deb",
        "application/x-rpm" => ".rpm",
        "application/msword" => ".doc",
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document" => ".docx",
        "application/vnd.ms-excel" => ".xls",
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet" => ".xlsx",
        "application/vnd.ms-powerpoint" => ".ppt",
        "application/vnd.openxmlformats-officedocument.presentationml.presentation" => ".pptx",
        "image/jpeg" => ".jpg",
        "image/png" => ".png",
        "image/webp" => ".webp",
        "image/gif" => ".gif",
        "image/avif" => ".avif",
        "image/svg+xml" => ".svg",
        "image/tiff" => ".tiff",
        "audio/mpeg" => ".mp3",
        "audio/flac" | "audio/x-flac" => ".flac",
        "audio/wav" | "audio/x-wav" => ".wav",
        "audio/ogg" => ".ogg",
        "audio/opus" => ".opus",
        "audio/mp4" | "audio/x-m4a" => ".m4a",
        "video/mp4" => ".mp4",
        "video/webm" => ".webm",
        "video/x-matroska" => ".mkv",
        "video/quicktime" => ".mov",
        "video/x-msvideo" => ".avi",
        "video/mp2t" => ".ts",
        _ => return None,
    })
}

/// Tambahkan ekstensi dari `Content-Type` kalau nama belum punya ekstensi.
///
/// Tanpa ini, URL seperti `https://cdn/v/8f72ab9c` atau endpoint `download.php`
/// berakhir sebagai berkas tanpa ekstensi, dan pemutar maupun file manager
/// tidak tahu harus membukanya dengan apa. Nama yang sudah berekstensi tidak
/// diubah.
pub(crate) fn with_content_type_extension(name: &str, content_type: &str) -> String {
    if extension_of(name).is_some() {
        return name.to_string();
    }
    let Some(extension) = extension_for_content_type(content_type) else {
        return name.to_string();
    };
    // `…/unduh/pdf` yang dilayani `application/pdf` tidak perlu jadi `pdf.pdf`.
    if name.eq_ignore_ascii_case(&extension[1..]) {
        return name.to_string();
    }
    truncate_filename(&format!("{name}{extension}"))
}

#[cfg(test)]
mod tests {
    use super::{
        content_disposition_filename, extension_for_content_type, extract_filename,
        is_generic_name, is_generic_stem, parent_directory_name, with_content_type_extension,
    };

    /// URL → (nama, dari_query). Isinya kasus nyata yang dulu berakhir sebagai
    /// `download`: path berakhir `/`, endpoint tanpa nama, dan ID di query.
    #[test]
    fn names_come_from_the_most_informative_source() {
        for (url, expected, from_query) in [
            // Tidak ada segmen yang menyebut nama berkas.
            ("https://example.com/files/", "download", false),
            ("https://example.com/", "download", false),
            // Induk yang hanya ID atau kata umum tidak dipakai sebagai nama.
            ("https://example.com/api/v1/files/12345/", "download", false),
            // Induk yang berarti tetap dipakai.
            ("https://example.com/releases/v1.2.0/", "v1.2.0", false),
            ("https://example.com/unduh/laporan", "laporan", false),
            // Path biasa, termasuk yang ber-URL-encoding.
            ("https://cdn.site/v/8f72ab9c", "8f72ab9c", false),
            ("https://example.com/d/xyz.mkv?token=abc", "xyz.mkv", false),
            (
                "https://example.com/video%20final.mp4",
                "video final.mp4",
                false,
            ),
            // Traversal tetap tidak bisa keluar dari download_dir.
            (
                "https://example.com/..%2F..%2Fetc%2Fpasswd",
                "passwd",
                false,
            ),
        ] {
            assert_eq!(
                extract_filename(url),
                (expected.to_string(), from_query),
                "url {url}"
            );
        }
    }

    #[test]
    fn explicit_filename_query_beats_a_path_that_only_has_an_id() {
        assert_eq!(
            extract_filename("https://cdn.site/v/8f72ab9c?filename=video%20final.mp4"),
            ("video final.mp4".to_string(), true)
        );
        // `?filename=` tetap menang walau path sudah menyebut nama berkas.
        assert_eq!(
            extract_filename("https://example.com/video.mp4?filename=other.mp4"),
            ("other.mp4".to_string(), true)
        );
        // Parameter kosong bukan nama: jatuh ke path.
        assert_eq!(
            extract_filename("https://example.com/a.zip?filename="),
            ("a.zip".to_string(), false)
        );
    }

    #[test]
    fn loose_query_names_only_win_when_the_path_is_an_endpoint() {
        // Endpoint generik: nama berkasnya hanya disebut di query.
        assert_eq!(
            extract_filename("https://example.com/download?file=video.mp4"),
            ("video.mp4".to_string(), true)
        );
        assert_eq!(
            extract_filename("https://example.com/get.php?file=video.mp4"),
            ("video.mp4".to_string(), true)
        );
        assert_eq!(
            extract_filename("https://example.com/files/?name=video.mkv"),
            ("video.mkv".to_string(), true)
        );
        assert_eq!(
            extract_filename("https://example.com/get?id=42&name=Laporan.pdf"),
            ("Laporan.pdf".to_string(), true)
        );
        // Path sudah menyebut nama berkas: query yang lemah tidak boleh menang.
        assert_eq!(
            extract_filename("https://example.com/report.pdf?name=foo"),
            ("report.pdf".to_string(), false)
        );
        // Nilai query tanpa huruf (`?download=1`) bukan nama berkas.
        assert_eq!(
            extract_filename("https://example.com/a.zip?download=1"),
            ("a.zip".to_string(), false)
        );
        assert_eq!(
            extract_filename("https://example.com/?download=1"),
            ("download".to_string(), false)
        );
    }

    #[test]
    fn endpoint_names_lose_the_script_extension() {
        assert_eq!(
            extract_filename("https://example.com/download.php"),
            ("download".to_string(), false)
        );
        assert_eq!(
            extract_filename("https://example.com/getfile.aspx?fileID=9"),
            ("getfile".to_string(), false)
        );
        // Ekstensi yang menyebut isi berkas tidak dibuang.
        assert_eq!(
            extract_filename("https://example.com/download.mp4"),
            ("download.mp4".to_string(), false)
        );
    }

    #[test]
    fn content_type_supplies_the_extension_when_no_name_does() {
        for (name, content_type, expected) in [
            ("download", "application/pdf", "download.pdf"),
            ("8f72ab9c", "video/mp4", "8f72ab9c.mp4"),
            ("d", "application/zip; charset=binary", "d.zip"),
            // Nama yang sudah berekstensi tidak diubah.
            ("report.pdf", "application/pdf", "report.pdf"),
            // Jenis yang tidak menyebut isi tidak memberi ekstensi.
            ("download", "text/html", "download"),
            ("download", "application/octet-stream", "download"),
            // `…/unduh/pdf` tidak perlu jadi `pdf.pdf`.
            ("pdf", "application/pdf", "pdf"),
        ] {
            assert_eq!(with_content_type_extension(name, content_type), expected);
        }

        assert_eq!(extension_for_content_type("Application/PDF"), Some(".pdf"));
        assert_eq!(extension_for_content_type("video/x-matroska"), Some(".mkv"));
        assert_eq!(extension_for_content_type("text/plain"), None);
    }

    #[test]
    fn content_disposition_decodes_percent_encoded_names() {
        assert_eq!(
            content_disposition_filename("attachment; filename=\"Laporan%20Akhir.pdf\"").as_deref(),
            Some("Laporan Akhir.pdf")
        );
        // Bukan percent-encoding sah: nama dipertahankan apa adanya.
        assert_eq!(
            content_disposition_filename("attachment; filename=\"laporan 50%.pdf\"").as_deref(),
            Some("laporan 50%.pdf")
        );
        // `filename*` tetap didahulukan daripada `filename`.
        assert_eq!(
            content_disposition_filename(
                "attachment; filename=\"Laporan%20Akhir.pdf\"; filename*=UTF-8''Raport%20Final.pdf"
            )
            .as_deref(),
            Some("Raport Final.pdf")
        );
        assert_eq!(
            content_disposition_filename("attachment; filename=\"\""),
            None
        );
    }

    #[test]
    fn parent_directory_is_used_only_when_it_means_something() {
        assert_eq!(
            parent_directory_name("https://cdn.site/film/index.m3u8").as_deref(),
            Some("film")
        );
        assert_eq!(
            parent_directory_name("https://cdn.site/hls/index.m3u8"),
            None
        );
        assert_eq!(
            parent_directory_name("https://cdn.site/api/files/12345/x.m3u8"),
            None
        );
        // Shard satu-dua huruf bukan judul.
        assert_eq!(parent_directory_name("https://cdn.site/v/index.m3u8"), None);
        assert_eq!(parent_directory_name("https://cdn.site/stream.m3u8"), None);
    }

    #[test]
    fn generic_names_do_not_swallow_real_files() {
        assert!(is_generic_stem("index"));
        assert!(is_generic_stem("Download"));
        assert!(is_generic_name("download"));
        assert!(is_generic_name("download.php"));
        assert!(!is_generic_name("download.mp4"));
        assert!(!is_generic_name("index.zip"));
        assert!(!is_generic_name("film"));
    }
}
