//! Header kontekstual dari browser: `Cookie` origin-bound dan `User-Agent`.
//!
//! Dipisah dari `download.rs` (audit M-01). Kedua tipe ini murni: tidak ada
//! jaringan, disk, maupun database di sini — hanya validasi string menjadi
//! header yang aman dikirim. `download.rs` mengekspornya kembali lewat
//! `pub(crate) use`, jadi jalur `crate::download::Cookie` dan
//! `crate::download::clean_user_agent` tidak berubah untuk pemakai lain
//! (`server.rs`, `app.rs`).

/// Panjang maksimum header `User-Agent` dari browser yang diterima, dalam byte.
pub const MAX_USER_AGENT_LEN: usize = 512;

/// Validasi header `User-Agent` kiriman browser.
///
/// Menolak karakter kontrol SEBELUM trim (sama seperti `Cookie` dan
/// `FilenameHint`) agar protokol socket satu baris maupun header HTTP tidak
/// bisa diinjeksi CR/LF, serta menolak nilai non-ASCII tampak yang ditolak
/// `reqwest::header::HeaderValue`.
pub fn clean_user_agent(raw: &str) -> Option<String> {
    if raw.chars().any(char::is_control) {
        return None;
    }
    let value = raw.trim();
    if value.is_empty() || value.len() > MAX_USER_AGENT_LEN {
        return None;
    }
    reqwest::header::HeaderValue::from_str(value).ok()?;
    Some(value.to_string())
}

/// Panjang maksimum header `Cookie` yang diterima, dalam byte.
pub const MAX_COOKIE_LEN: usize = 32_768;

/// Header `Cookie` milik satu unduhan.
///
/// Dibungkus tipe sendiri supaya isinya tidak mungkin ikut tercetak: `Debug`
/// ditulis manual dan menyensor nilainya, jadi `{:?}` pada `Request` atau
/// `FileInfo` — termasuk yang tidak sengaja masuk log diagnostik — tidak
/// pernah membocorkan sesi login user.
///
/// Sengaja **tidak dipersisten**: cookie hanya hidup di memori selama aplikasi
/// berjalan (lihat `App::cookies`). Konsekuensinya setelah restart unduhan yang
/// butuh login harus dikirim ulang dari browser; sebagai gantinya tidak ada sesi
/// user yang mengendap sebagai plaintext di `downloads.db`.
///
/// Selain itu cookie **terikat pada origin tempat ia dikumpulkan** dan hanya
/// dipasang pada request ke origin yang sama. Unduhan sering ter-redirect ke
/// CDN di host lain, dan URL final itulah yang dipakai semua request chunk —
/// tanpa pengikat ini, sesi login user untuk `situs.com` ikut terkirim ke
/// `cdn.pihak-ketiga.com`.
#[derive(Clone, PartialEq, Eq)]
pub struct Cookie {
    value: String,
    /// Origin (`https://host[:port]`) tempat cookie ini dikumpulkan browser.
    origin: String,
}

impl Cookie {
    /// Bangun dari header `Cookie` mentah (`nama=nilai; nama2=nilai2`) untuk
    /// `origin_url` — URL yang cookie-nya diambil oleh browser.
    ///
    /// `None` kalau kosong, lebih dari `MAX_COOKIE_LEN` byte, mengandung
    /// karakter kontrol, atau `origin_url` bukan http(s) yang bisa diparse.
    ///
    /// Karakter kontrol penting ditolak: socket DLM memakai protokol satu baris
    /// per request, jadi CR/LF di dalam cookie akan memecah satu request menjadi
    /// dua dan membuka jalan untuk menyuntik request lain.
    pub fn for_url(raw: &str, origin_url: &str) -> Option<Self> {
        // Karakter kontrol diperiksa SEBELUM trim. Kalau trim() dijalankan
        // lebih dulu, "sess=abc\r" akan "dirapikan" menjadi nilai yang tampak
        // sah — padahal pengirimnya jelas mengirim sesuatu yang tidak wajar,
        // dan menormalkan input mencurigakan bukan tugas lapisan ini.
        if raw.chars().any(|char| char.is_control()) {
            return None;
        }
        let value = raw.trim();
        if value.is_empty() || value.len() > MAX_COOKIE_LEN {
            return None;
        }
        let parsed = url::Url::parse(origin_url).ok()?;
        // Hanya http(s): skema lain tidak punya origin yang bisa dicocokkan
        // dengan request unduhan, dan memang tidak pernah sampai ke sini
        // (server menolak skema non-http lebih dulu).
        if !matches!(parsed.scheme(), "http" | "https") {
            return None;
        }
        let origin = parsed.origin().ascii_serialization();
        if origin == "null" {
            return None;
        }
        Some(Self {
            value: value.to_string(),
            origin,
        })
    }

    /// Apakah cookie ini boleh dipasang pada request ke `request_url`?
    ///
    /// Hanya kalau origin-nya identik (skema + host + port). URL rusak atau
    /// origin yang berbeda berarti cookie TIDAK dikirim — gagal aman.
    pub fn applies_to(&self, request_url: &str) -> bool {
        match url::Url::parse(request_url) {
            Ok(parsed) => parsed.origin().ascii_serialization() == self.origin,
            Err(_) => false,
        }
    }

    /// Nilai yang dipasang di header `Cookie`.
    pub fn header_value(&self) -> &str {
        &self.value
    }

    /// Origin tempat cookie ini dikumpulkan. Bukan rahasia (hanya skema+host),
    /// dan berguna untuk mendiagnosis "kenapa cookie saya tidak dikirim".
    pub fn origin(&self) -> &str {
        &self.origin
    }
}

impl std::fmt::Debug for Cookie {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Cookie(<{} byte ke {}, disensor>)",
            self.value.len(),
            self.origin
        )
    }
}
