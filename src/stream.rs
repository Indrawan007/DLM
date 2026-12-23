//! Pengenalan dan parser playlist HLS (M3U8) — jalur unduh stream native.
//!
//! Fase 3 dari `docs/rencana-fitur-download-video.md`, **Opsi B**: segmen
//! diunduh DLM sendiri supaya resume per segmen, `RateLimiter`, dan
//! `CancellationToken` yang sudah ada tetap berlaku. Tidak ada proses anak,
//! jadi tidak ada rahasia yang bocor lewat argv (`/proc/<pid>/cmdline` bisa
//! dibaca semua user lokal) dan `ffmpeg` tidak jadi dependensi.
//!
//! Cakupan modul ini sengaja sempit dan jujur:
//!
//! - **HLS saja.** DASH ditolak dengan pesan jelas: video dan audionya berada
//!   di `Representation` terpisah dan wajib di-mux, yang tanpa ffmpeg berarti
//!   menulis multiplexer MP4 sendiri.
//! - **AES-128 dibuka sendiri; metode lain ditolak.** `METHOD=AES-128` menyebut
//!   URI kuncinya di dalam playlist, jadi kuncinya diunduh dan segmennya
//!   didekripsi di sini (lihat `crate::aes`). SAMPLE-AES dan metode lain tetap
//!   ditolak, dan pesannya menyebut metodenya: hanya sebagian NAL unit yang
//!   terenkripsi di sana, jadi mendekripsi seluruh segmen sebagai CBC
//!   menghasilkan berkas yang tidak bisa diputar — lebih buruk daripada tidak
//!   mengunduh.
//! - **Audio terpisah (`#EXT-X-MEDIA:TYPE=AUDIO`) ikut ditandai.** Menggabungkan
//!   segmen video saja akan menghasilkan berkas bisu, dan itu lebih buruk
//!   daripada tidak mengunduh.
//!
//! Keluaran penggabungan segmen: concat **MPEG-TS** sah tanpa muxer apa pun
//! (itu sebabnya HLS memakai TS) dan diberi ekstensi `.ts`; untuk **fMP4**
//! (`#EXT-X-MAP`), init segment ditulis lebih dulu lalu fragmen-fragmennya
//! disambung, yang hasilnya fragmented MP4 dan diberi ekstensi `.mp4`.

use anyhow::{bail, Context, Result};
use url::Url;

/// Batas ukuran manifest yang dibaca, dalam byte.
///
/// Playlist HLS yang wajar berukuran kilobyte, tapi film panjang dengan token
/// di setiap URL segmen bisa mencapai beberapa megabyte: `MAX_SEGMENTS` baris
/// sepanjang 400 byte. Lewat dari ini ditolak, bukan dipotong — playlist yang
/// terpotong menghasilkan video yang berhenti di tengah tanpa satu pesan pun.
///
/// Batas ini dijaga SELAMA body
/// dibaca, bukan sesudahnya — alasan yang sama dengan `BufReader::take` di
/// `src/server.rs`: memeriksa panjang setelah seluruhnya masuk memori berarti
/// satu URL nakal bisa memaksa alokasi tak terbatas.
pub const MAX_MANIFEST_BYTES: usize = 8 * 1024 * 1024;

/// Batas jumlah kualitas yang dibaca dari satu master playlist.
pub const MAX_VARIANTS: usize = 24;

/// Batas jumlah segmen dalam satu media playlist.
///
/// Film 3 jam dengan segmen 2 detik berisi ~5400 segmen, jadi batas ini longgar
/// tapi tetap membuat playlist rusak (atau live yang dibiarkan berhari-hari)
/// gagal dengan pesan, bukan memakan memori tanpa ujung.
pub const MAX_SEGMENTS: usize = 20_000;

/// Jenis manifest yang dikenali DLM.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Hls,
    Dash,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::Hls => "HLS",
            Kind::Dash => "DASH",
        }
    }

    /// Nilai kolom `kind` di SQLite.
    ///
    /// Terpisah dari [`Kind::label`]: yang disimpan adalah penanda stabil
    /// lowercase untuk dibaca ulang setelah restart, sedangkan label adalah
    /// teks untuk user dan boleh berubah kapan saja.
    pub fn db_value(self) -> &'static str {
        match self {
            Kind::Hls => "hls",
            Kind::Dash => "dash",
        }
    }

    /// Ekstensi manifest yang biasa dipakai, untuk pengenalan dari ekor URL.
    fn extensions(self) -> &'static [&'static str] {
        match self {
            Kind::Hls => &[".m3u8", ".m3u"],
            Kind::Dash => &[".mpd"],
        }
    }
}

/// Kenali manifest dari Content-Type lebih dulu, lalu dari ekor path.
///
/// Content-Type didahulukan karena lebih bisa dipercaya: banyak situs menyajikan
/// manifest tanpa ekstensi di URL-nya (`/manifest?token=…`). Ekor path tetap
/// diperiksa karena tidak sedikit server yang mengirim `text/plain` atau
/// `application/octet-stream` untuk `.m3u8` — dan kalau kita menyerah di sana,
/// DLM akan menyimpan playlist sebagai berkas teks.
pub fn manifest_kind(content_type: &str, url: &str) -> Option<Kind> {
    let lowered = content_type.to_ascii_lowercase();
    if lowered.contains("mpegurl") {
        return Some(Kind::Hls);
    }
    // application/dash+xml mengandung "xml", jadi pemeriksaan ini harus lebih
    // dulu daripada penyaring jenis non-media di bawah.
    if lowered.contains("dash+xml") {
        return Some(Kind::Dash);
    }

    let path = Url::parse(url)
        .map(|parsed| parsed.path().to_ascii_lowercase())
        .unwrap_or_default();
    // Jenis non-media yang jelas: `.m3u8` di ujung URL tetap manifest walau
    // server mengirim HTML (halaman error), tapi `.mp4` yang dilayani sebagai
    // `text/html` bukan video.
    [Kind::Hls, Kind::Dash]
        .into_iter()
        .find(|&kind| kind.extensions().iter().any(|ext| path.ends_with(ext)))
}

// ═══════════════════════════════════════════
//  STRUKTUR PLAYLIST
// ═══════════════════════════════════════════

/// Satu pilihan kualitas di master playlist.
#[derive(Debug, Clone, PartialEq)]
pub struct Variant {
    pub bandwidth: u64,
    pub average_bandwidth: u64,
    pub resolution: Option<(u32, u32)>,
    pub codecs: String,
    /// URL media playlist kualitas ini, sudah absolut.
    pub url: String,
}

impl Variant {
    /// Tinggi gambar dalam pixel, untuk memilih kualitas tanpa melebihi
    /// keinginan user. 0 kalau master playlist tidak menyebut `RESOLUTION`.
    pub fn height(&self) -> u32 {
        self.resolution.map(|(_, height)| height).unwrap_or(0)
    }

    /// Angka bitrate variant ini, dalam satuan yang dipakai seluruh playlist.
    ///
    /// `by_average` datang dari [`rate_basis`], jadi semua variant dibandingkan
    /// dengan satuan yang sama — lihat alasan di sana.
    pub fn rate(&self, by_average: bool) -> u64 {
        if by_average {
            self.average_bandwidth
        } else {
            self.bandwidth
        }
    }

    /// Bentuk ringkas untuk daftar kualitas: `1920x1080 @ 4800 kbps rata-rata`.
    ///
    /// Angka yang ditampilkan adalah angka yang dipakai memilih. Kata
    /// "rata-rata" disebut eksplisit karena tidak sama dengan `BANDWIDTH` yang
    /// tertulis di playlist, dan user yang mencocokkan keduanya berhak tahu
    /// kenapa berbeda.
    ///
    /// Publik karena dipakai di luar modul ini: label kualitas yang terpilih
    /// ikut dilaporkan ke TUI lewat `ManifestSummary::quality`.
    pub fn summarize(&self, by_average: bool) -> String {
        let resolution = match self.resolution {
            Some((width, height)) => format!("{width}x{height}"),
            None => "resolusi tidak disebut".to_string(),
        };
        let rate = self.rate(by_average) / 1000;
        let suffix = if by_average {
            " kbps rata-rata"
        } else {
            " kbps"
        };
        format!("{resolution} @ {rate}{suffix}")
    }

    /// Bentuk lengkap, termasuk codec — dipakai untuk kualitas yang benar-benar
    /// diunduh, karena codec menentukan apakah hasilnya bisa diputar.
    fn describe(&self, by_average: bool) -> String {
        let codecs = if self.codecs.is_empty() {
            "codec tidak disebut".to_string()
        } else {
            self.codecs.clone()
        };
        format!("{} ({codecs})", self.summarize(by_average))
    }
}

/// Satuan bitrate untuk SATU master playlist: `true` berarti rata-rata.
///
/// `AVERAGE-BANDWIDTH` adalah dasar yang lebih baik. `BANDWIDTH` adalah laju
/// puncak yang dijamin encoder, dan encoder VBR justru menaruh puncak tinggi
/// pada variant berkualitas rendah — scene kompleks sebentar saja sudah cukup.
/// Mengurutkan lewat puncak bisa memilih 720p @ puncak 7 Mbps di atas 1080p @
/// puncak 5 Mbps: user mendapat berkas lebih besar untuk gambar lebih kecil,
/// tanpa satu pesan pun yang menjelaskan kenapa.
///
/// Tapi aturannya semua-atau-tidak-sama-sekali. `AVERAGE-BANDWIDTH` opsional,
/// dan membandingkan rata-rata satu variant dengan puncak variant lain selalu
/// menghukum variant yang kebetulan jujur (rata-rata pasti di bawah puncak),
/// jadi kalau ada satu saja variant yang tidak menyatakannya seluruh peringkat
/// kembali ke `BANDWIDTH` — angka yang wajib ada di setiap `#EXT-X-STREAM-INF`.
pub fn rate_basis(variants: &[Variant]) -> bool {
    !variants.is_empty() && variants.iter().all(|variant| variant.average_bandwidth > 0)
}

/// Satu segmen di media playlist.
#[derive(Debug, Clone, PartialEq)]
pub struct Segment {
    /// URL segmen, sudah absolut (diselesaikan terhadap URL FINAL manifest).
    pub url: String,
    pub duration: f64,
    /// `#EXT-X-BYTERANGE`: sebagian byte dari URL itu, bukan seluruhnya.
    ///
    /// HLS boleh memotong satu berkas besar menjadi banyak segmen, dan ini
    /// umum pada fMP4. Tanpa rentang ini setiap segmen mengunduh SELURUH
    /// berkas: hasilnya bukan video rusak biasa, melainkan berkas berukuran
    /// puluhan kali lipat yang isinya pengulangan.
    pub byte_range: Option<ByteRange>,
    /// `#EXT-X-KEY` yang berlaku untuk segmen INI.
    ///
    /// Disimpan per segmen, bukan sekali per playlist, karena satu playlist
    /// boleh mengganti kunci di tengah: tag kunci berlaku untuk semua segmen
    /// sesudahnya sampai tag kunci berikutnya, dan `METHOD=NONE` mematikan
    /// enkripsi untuk sisanya. Menyimpan satu kunci "milik playlist" akan
    /// mendekripsi segmen awal dengan kunci segmen akhir.
    pub key: Option<KeyMethod>,
}

impl Segment {
    /// Menunjuk byte yang sama di server, terlepas dari durasi dan kuncinya.
    fn same_source(&self, other: &Segment) -> bool {
        self.url == other.url && self.byte_range == other.byte_range
    }
}

/// Rentang byte satu segmen di dalam berkas yang dipakai bersama.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ByteRange {
    /// Byte pertama, inklusif.
    pub offset: u64,
    /// Banyaknya byte. Selalu > 0: rentang kosong ditolak saat parse.
    pub length: u64,
}

impl ByteRange {
    /// Nilai header `Range` untuk rentang ini. Batas atasnya inklusif, jadi
    /// satu byte pertama sebuah berkas adalah `bytes=0-0`.
    pub fn header_value(&self) -> String {
        let end = self.offset.saturating_add(self.length.saturating_sub(1));
        format!("bytes={}-{end}", self.offset)
    }

    /// Byte pertama SESUDAH rentang ini — dipakai `#EXT-X-BYTERANGE` tanpa
    /// offset, yang artinya "lanjutkan dari ujung segmen sebelumnya".
    fn end(&self) -> u64 {
        self.offset.saturating_add(self.length)
    }
}

/// Metode enkripsi yang disebut `#EXT-X-KEY`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyMethod {
    /// AES-128-CBC atas seluruh segmen. Satu-satunya yang bisa dibuka DLM
    /// sendiri: kuncinya diunduh dari `uri` dan dekripsinya dikerjakan
    /// `crate::aes` sambil byte segmen tiba.
    Aes128 { uri: String, iv: Option<String> },
    /// SAMPLE-AES (umum di HLS Apple): hanya sebagian NAL unit yang terenkripsi,
    /// jadi tidak bisa dibuka dengan dekripsi CBC biasa.
    SampleAes,
    /// Metode lain (`NONE` tidak pernah sampai ke sini).
    Other(String),
}

impl KeyMethod {
    /// Nama metode untuk log dan panel, plus dari mana kuncinya diminta kalau
    /// metodenya AES-128.
    ///
    /// URI-nya dipotong [`truncate_url`] seperti URL segmen di `describe`
    /// playlist. Alasannya bukan estetika: string ini masuk log diagnostik, dan
    /// URI kunci rutin membawa token sesi di query string-nya — persis jenis
    /// nilai yang di tempat lain hanya dicatat panjangnya. Yang dipakai
    /// mengunduh tetap `uri` utuh di dalam enum-nya; pemotongan ini hanya untuk
    /// yang dicetak.
    pub fn describe(&self) -> String {
        match self {
            KeyMethod::Aes128 { uri, iv } => {
                let kunci = truncate_url(uri);
                match iv {
                    Some(iv) => format!("AES-128 (kunci {kunci}, IV {iv})"),
                    None => format!("AES-128 (kunci {kunci}, IV dari nomor segmen)"),
                }
            }
            KeyMethod::SampleAes => "SAMPLE-AES".to_string(),
            KeyMethod::Other(method) => method.clone(),
        }
    }

    /// Apakah DLM bisa membuka metode ini sendiri.
    ///
    /// Hanya AES-128. Kuncinya tersedia di URI yang tertulis di playlist dan
    /// SELURUH segmen adalah ciphertext AES-128-CBC penuh dengan padding
    /// PKCS#7, jadi membukanya tidak perlu tahu apa pun tentang isi segmennya.
    ///
    /// SAMPLE-AES sengaja di luar jangkauan: yang terenkripsi di sana hanya sebagian
    /// NAL unit, dan sisanya (header, tabel PAT/PMT, kotak `moof`) dibiarkan
    /// terbuka. Membuka seluruh segmen sebagai CBC tidak menghasilkan video —
    /// untuk itu perlu parser TS/MP4 yang tahu bagian mana yang terenkripsi,
    /// dan hasilnya tetap tidak bisa diputar pemutar biasa tanpa dekripsi CENC.
    pub fn is_supported(&self) -> bool {
        matches!(self, KeyMethod::Aes128 { .. })
    }
}

/// IV bawaan untuk segmen bernomor `sequence`: angkanya sebagai bilangan 128
/// bit big-endian (RFC 8216 §5.2).
///
/// Dipakai kalau `#EXT-X-KEY` tidak menyebut `IV`. Nomornya sendiri adalah
/// `media_sequence` playlist ditambah posisi segmen.
pub fn sequence_iv(sequence: u64) -> [u8; crate::aes::BLOCK_SIZE] {
    let mut iv = [0u8; crate::aes::BLOCK_SIZE];
    let tail = crate::aes::BLOCK_SIZE - 8;
    iv[tail..].copy_from_slice(&sequence.to_be_bytes());
    iv
}

/// Nilai atribut `IV` pada `#EXT-X-KEY` → 16 byte.
///
/// RFC 8216 §4.3.4.4 mendefinisikannya sebagai bilangan bulat 128 bit dalam
/// heksadesimal, dengan awalan `0x`/`0X`. Digitnya boleh kurang dari 32, dan
/// itu berarti nol DI DEPAN — `IV=0x1` adalah angka satu, bukan satu byte di
/// ujung. Membacanya sebagai `u128` lalu mengambil byte big-endian membuat
/// aturan itu berlaku sendiri tanpa perlu diisi nol manual.
pub fn parse_iv(text: &str) -> Result<[u8; crate::aes::BLOCK_SIZE]> {
    let text = text.trim();
    let lowered = text.to_ascii_lowercase();
    let digits = lowered.strip_prefix("0x").unwrap_or(&lowered);
    if digits.len() > 2 * crate::aes::BLOCK_SIZE {
        bail!("#EXT-X-KEY IV=\"{text}\" lebih dari 32 digit heksadesimal (128 bit)");
    }
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("#EXT-X-KEY IV=\"{text}\" bukan angka heksadesimal 128 bit");
    }
    let Ok(number) = u128::from_str_radix(digits, 16) else {
        bail!("#EXT-X-KEY IV=\"{text}\" bukan angka heksadesimal 128 bit");
    };
    Ok(number.to_be_bytes())
}

/// Media playlist: daftar segmen yang benar-benar diunduh.
#[derive(Debug, Clone, PartialEq)]
pub struct MediaPlaylist {
    pub segments: Vec<Segment>,
    /// Jumlah `#EXTINF`, dibulatkan ke milidetik.
    pub total_duration: f64,
    pub target_duration: Option<f64>,
    /// `#EXT-X-MEDIA-SEQUENCE`: nomor segmen PERTAMA di playlist.
    ///
    /// Bukan hiasan. Kalau `#EXT-X-KEY` tidak menyebut `IV`, IV-nya adalah
    /// nomor urut segmen (RFC 8216 §5.2), dan nomor itu = nilai ini + posisi
    /// segmen. Playlist live yang digeser mulai dari ratusan ribu, jadi
    /// menganggapnya nol membuat setiap segmen terdekripsi jadi sampah.
    pub media_sequence: u64,
    /// `#EXT-X-ENDLIST` ada: playlist lengkap (VOD), bukan live yang tumbuh.
    pub ended: bool,
    pub playlist_type: Option<String>,
    /// `#EXT-X-MAP`: init segment fMP4 yang wajib ditulis lebih dulu.
    ///
    /// Kalau playlist menyebut lebih dari satu, ini yang melayani durasi
    /// terpanjang. Pemutar berbasis ffmpeg (mpv, VLC) hanya membaca header
    /// PERTAMA di berkas, jadi yang di depan harus milik isi utamanya, bukan
    /// milik iklan pembuka.
    pub init_segment: Option<Segment>,
    /// Header yang berlaku mulai segmen ke-N (berbasis nol), berurutan. Kosong
    /// kalau playlist hanya punya satu `#EXT-X-MAP`.
    ///
    /// Header berganti di sambungan iklan atau pergantian encoder. Setiap
    /// kelompok segmen didahului header-nya sendiri supaya berkasnya tetap
    /// memuat semua yang dibutuhkan untuk memutar tiap bagian.
    pub init_changes: Vec<(usize, Segment)>,
    /// Semua metode kunci yang disebut playlist, dalam urutan kemunculannya.
    pub keys: Vec<KeyMethod>,
    pub discontinuities: usize,
}

impl MediaPlaylist {
    /// fMP4 kalau ada init segment; tanpa `#EXT-X-MAP` segmennya MPEG-TS.
    pub fn is_fmp4(&self) -> bool {
        self.init_segment.is_some()
    }

    /// Ekstensi berkas hasil penggabungan segmen.
    ///
    /// Concat MPEG-TS menghasilkan berkas TS yang sah; init segment +
    /// fragmen fMP4 menghasilkan fragmented MP4 yang sah. Keduanya bisa
    /// diputar VLC/mpv tanpa muxer tambahan.
    pub fn output_extension(&self) -> &'static str {
        if self.is_fmp4() {
            "mp4"
        } else {
            "ts"
        }
    }

    /// Playlist ini menyebut setidaknya satu kunci.
    ///
    /// "Terenkripsi" TIDAK sama dengan "tidak bisa diunduh": AES-128 dibuka DLM
    /// sendiri. Yang menentukan bisa-tidaknya adalah [`unsupported_key`], jadi
    /// keduanya dilaporkan terpisah ke `ManifestSummary`.
    ///
    /// [`unsupported_key`]: MediaPlaylist::unsupported_key
    pub fn encrypted(&self) -> bool {
        !self.keys.is_empty()
    }

    /// Metode kunci pertama yang tidak bisa dibuka DLM, untuk pesan penolakan.
    ///
    /// `None` berarti playlist ini bisa diunduh: tidak menyebut kunci sama
    /// sekali, atau seluruh kuncinya AES-128.
    pub fn unsupported_key(&self) -> Option<String> {
        for key in &self.keys {
            if !key.is_supported() {
                return Some(key.describe());
            }
        }
        None
    }

    /// Satu baris ringkasan untuk log diagnostik dan pesan ke user.
    ///
    /// Sengaja menyebut hal-hal yang membuat stream TIDAK bisa diunduh (audio
    /// terpisah, live, metode kunci yang tidak bisa dibuka) DAN hal-hal yang
    /// mengubah cara unduhannya dikerjakan (enkripsi AES-128, segmen yang
    /// berbagi berkas, discontinuity), supaya alasan penolakan — dan pekerjaan
    /// ekstra yang akan terjadi — terlihat tanpa membaca playlist-nya sendiri.
    pub fn describe(&self) -> String {
        let mut parts = vec![format!("{} segmen", self.segments.len())];
        parts.push(format!("durasi {} dtk", self.total_duration));
        if let Some(target) = self.target_duration {
            parts.push(format!("target {target} dtk"));
        }
        parts.push(if self.ended {
            "VOD (#EXT-X-ENDLIST)".to_string()
        } else {
            "live (belum berakhir)".to_string()
        });
        if let Some(kind) = &self.playlist_type {
            parts.push(format!("tipe {kind}"));
        }
        parts.push(if self.is_fmp4() {
            "fMP4 (ada #EXT-X-MAP)".to_string()
        } else {
            "MPEG-TS".to_string()
        });
        if !self.init_changes.is_empty() {
            parts.push(format!(
                "header fMP4 berganti {} kali",
                self.init_changes.len()
            ));
        }
        if !self.keys.is_empty() {
            let methods: Vec<String> = self.keys.iter().map(KeyMethod::describe).collect();
            parts.push(format!("enkripsi {}", methods.join(", ")));
        }
        // Beberapa segmen bisa berbagi satu berkas besar dan dibedakan hanya
        // oleh rentang byte-nya; itu mengubah cara segmen diambil (header
        // Range wajib), jadi layak terlihat di log.
        if self.segments.iter().any(|s| s.byte_range.is_some()) {
            parts.push("segmen berbagi berkas (#EXT-X-BYTERANGE)".to_string());
        }
        if self.discontinuities > 0 {
            parts.push(format!("{} discontinuity", self.discontinuities));
        }
        if let (Some(first), Some(last)) = (self.segments.first(), self.segments.last()) {
            let longest = self
                .segments
                .iter()
                .map(|segment| segment.duration)
                .fold(0.0_f64, f64::max);
            parts.push(format!(
                "segmen terpanjang {longest} dtk; rentang {} … {}",
                truncate_url(&first.url),
                truncate_url(&last.url)
            ));
        }
        parts.join("; ")
    }
}

/// Master playlist: daftar kualitas, plus penanda yang membuat penggabungan
/// segmen tidak lagi cukup.
#[derive(Debug, Clone, PartialEq)]
pub struct MasterPlaylist {
    pub variants: Vec<Variant>,
    /// `#EXT-X-MEDIA:TYPE=AUDIO` dengan `URI=`: audio berada di playlist
    /// terpisah. Menggabungkan segmen video saja menghasilkan berkas bisu.
    pub external_audio: bool,
    /// `#EXT-X-MEDIA:TYPE=SUBTITLES` dengan `URI=`.
    pub external_subtitles: bool,
}

impl MasterPlaylist {
    /// Satu kalimat untuk log: semua kualitas yang ditawarkan (tinggi lebih
    /// dulu), lalu kualitas mana yang akan diunduh beserta codec-nya.
    ///
    /// Kedua bagiannya disebut. Tanpa daftar lengkap user tidak bisa menilai
    /// apakah pilihan DLM masuk akal; tanpa "dipilih" user tidak tahu kualitas
    /// mana yang sedang diunduh — dan kata "terbaik" akan mulai berbohong begitu
    /// batas bitrate bisa dikonfigurasi. `chosen` diterima dari pemanggil, bukan
    /// dihitung ulang di sini, supaya laporan ini tidak mungkin menyimpang dari
    /// pilihan yang sebenarnya dipakai.
    pub fn describe(&self, chosen: Option<&Variant>) -> String {
        let by_average = rate_basis(&self.variants);
        let mut sorted = self.variants.clone();
        // Urutan tampilan adalah tangga kualitas: tinggi gambar lebih dulu,
        // bitrate sebagai pemecah seri. `reverse` karena `sort_by_key` hanya
        // bisa menaik, dan urutan di daftar ini tidak harus sama dengan urutan
        // peringkat di `pick_variant` — bagian "dipilih" yang menyebut
        // keputusannya.
        sorted.sort_by_key(|v| (v.height(), v.rate(by_average)));
        sorted.reverse();
        // Codec hanya untuk yang terpilih: daftar enam kualitas dengan codec
        // lengkap akan terpotong oleh batas panjang log, dan yang terpotong
        // adalah justru kualitas rendah di ujung daftar.
        let list: Vec<String> = sorted.iter().map(|v| v.summarize(by_average)).collect();
        let mut parts = if list.is_empty() {
            vec!["tanpa kualitas".to_string()]
        } else {
            vec![format!("{} kualitas: {}", list.len(), list.join(", "))]
        };
        if self.external_audio {
            parts.push("audio di playlist terpisah (#EXT-X-MEDIA)".to_string());
        }
        if self.external_subtitles {
            parts.push("subtitle terpisah".to_string());
        }
        if let Some(variant) = chosen {
            parts.push(format!("dipilih {}", variant.describe(by_average)));
        }
        parts.join("; ")
    }
}

/// Hasil parse satu manifest.
// Dibuat sekali per playlist lalu langsung diurai; membungkusnya dengan `Box`
// tidak menghemat apa pun.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq)]
pub enum Playlist {
    Master(MasterPlaylist),
    Media(MediaPlaylist),
}

/// Ringkasan manifest yang menempel pada [`crate::download::FileInfo`].
///
/// Sengaja hanya ringkasan, bukan playlist utuh: daftar segmen bisa berubah
/// (terutama untuk live), jadi worker mengunduh mem-parse ulang manifest-nya
/// sendiri saat mulai. Yang dibutuhkan di sini hanya cukup untuk memutuskan
/// "bisa diunduh atau tidak" dan untuk menampilkan alasan ke user.
#[derive(Debug, Clone, PartialEq)]
pub struct ManifestSummary {
    pub kind: Kind,
    /// URL media playlist yang akan diunduh (sudah lewat pemilihan kualitas
    /// kalau manifest awalnya master playlist).
    pub playlist_url: String,
    pub segment_count: usize,
    pub duration_secs: f64,
    pub ended: bool,
    /// Playlist menyebut setidaknya satu `#EXT-X-KEY` yang aktif.
    ///
    /// Ini BUKAN alasan penolakan lagi: AES-128 terenkripsi dan tetap bisa
    /// diunduh. Yang menolak adalah [`unsupported_key`](Self::unsupported_key).
    pub encrypted: bool,
    /// Metode `#EXT-X-KEY` yang tidak bisa dibuka DLM, kalau ada.
    ///
    /// Dipisah dari `encrypted` supaya alasan penolakan bisa menyebut
    /// metodenya. "Playlist terenkripsi" saja tidak bisa ditindaklanjuti user:
    /// untuk AES-128 jawabannya "coba versi DLM yang lebih baru", untuk
    /// SAMPLE-AES jawabannya "tidak akan pernah bisa".
    pub unsupported_key: Option<String>,
    pub external_audio: bool,
    /// Ekstensi berkas hasil penggabungan segmen: `ts` atau `mp4`.
    pub container: &'static str,
    /// Ringkasan satu baris untuk log diagnostik.
    pub detail: String,
    /// Kualitas yang dipilih dari master playlist, misalnya
    /// `1920x1080 @ 4800 kbps rata-rata`. `None` kalau manifest-nya langsung
    /// media playlist — tidak ada pilihan yang dibuat.
    ///
    /// Ini jawaban "DLM mengunduh yang mana?" tanpa harus membuka log: angka
    /// yang ditulis di sini adalah angka yang dipakai memilih, jadi kalau user
    /// membatasi bitrate dan hasilnya lebih rendah dari yang terbaik di
    /// playlist, alasannya terlihat di baris yang sama.
    pub quality: Option<String>,
}

impl ManifestSummary {
    /// Ringkasan dari media playlist yang sudah di-parse.
    ///
    /// Dipakai dua kali untuk stream yang sama: saat probe (untuk dilaporkan ke
    /// user) dan saat unduhan benar-benar dimulai (playlist dibaca ulang, jadi
    /// penolakan seperti "terenkripsi" diperiksa terhadap keadaan terkini).
    pub fn from_media(media: &MediaPlaylist, playlist_url: &str, external_audio: bool) -> Self {
        ManifestSummary {
            kind: Kind::Hls,
            playlist_url: playlist_url.to_string(),
            segment_count: media.segments.len(),
            duration_secs: media.total_duration,
            ended: media.ended,
            encrypted: media.encrypted(),
            unsupported_key: media.unsupported_key(),
            external_audio,
            container: media.output_extension(),
            detail: media.describe(),
            quality: None,
        }
    }

    /// Alasan stream ini belum bisa diunduh, atau `None` kalau bisa.
    ///
    /// Urutannya penting: sebut hal yang paling spesifik lebih dulu, karena
    /// pesan inilah yang dibaca user di TUI.
    pub fn blocker(&self) -> Option<String> {
        if self.kind == Kind::Dash {
            return Some(
                "manifest DASH: video dan audio berada di track terpisah dan wajib \
                 di-mux, yang belum didukung jalur native"
                    .to_string(),
            );
        }
        if let Some(method) = &self.unsupported_key {
            let reason = format!(
                "playlist terenkripsi dengan {method}; yang bisa dibuka DLM \
                 sendiri hanya AES-128 (#EXT-X-KEY:METHOD=AES-128)"
            );
            return Some(reason);
        }
        if self.external_audio {
            return Some(
                "audio berada di playlist terpisah (#EXT-X-MEDIA); menggabung \
                 segmen video saja akan menghasilkan berkas bisu"
                    .to_string(),
            );
        }
        if self.segment_count == 0 {
            return Some("playlist tidak memuat segmen".to_string());
        }
        None
    }
}

/// Nama berkas init segment (`#EXT-X-MAP`) di direktori kerja segmen.
///
/// Bukan `seg-00000`: init segment bukan bagian dari urutan `#EXTINF`, dan
/// memberi nama sendiri membuat kesalahan penempatan terlihat dari namanya.
pub const INIT_SEGMENT_NAME: &str = "init";

/// Nama berkas satu segmen di direktori kerja, dalam urutan playlist.
///
/// Lima digit karena `MAX_SEGMENTS` 20.000, dan lebar tetap supaya urutan nama
/// di direktori sama dengan urutan putar — berguna saat user memeriksa sisa
/// unduhan yang gagal di file manager.
pub fn segment_name(index: usize) -> String {
    format!("seg-{index:05}")
}

/// Potong URL untuk pesan satu baris: yang berguna adalah bentuknya, bukan
/// token query-nya yang bisa ratusan karakter.
fn truncate_url(url: &str) -> String {
    crate::ui::truncate(url, 72)
}

// ═══════════════════════════════════════════
//  PARSER
// ═══════════════════════════════════════════

/// Parse satu manifest HLS. `base_url` harus URL FINAL manifest (sesudah
/// redirect), karena URI di dalamnya relatif terhadap lokasi itu.
pub fn parse_playlist(text: &str, base_url: &str) -> Result<Playlist> {
    let base = Url::parse(base_url).context("URL manifest tidak sah")?;

    let mut valid = false;
    let mut variants: Vec<Variant> = Vec::new();
    let mut saw_stream_inf = false;
    let mut external_audio = false;
    let mut external_subtitles = false;

    let mut segments: Vec<Segment> = Vec::new();
    let mut total_duration = 0.0_f64;
    let mut target_duration: Option<f64> = None;
    let mut ended = false;
    let mut playlist_type: Option<String> = None;
    // Tiap `#EXT-X-MAP` beserta indeks segmen pertama yang memakainya.
    let mut maps: Vec<(usize, Segment)> = Vec::new();
    let mut keys: Vec<KeyMethod> = Vec::new();
    // Kunci yang berlaku untuk segmen BERIKUTNYA. `keys` di atas hanya daftar
    // untuk ringkasan; yang menentukan dekripsi tiap segmen adalah nilai ini.
    let mut current_key: Option<KeyMethod> = None;
    let mut media_sequence = 0u64;
    let mut discontinuities = 0usize;

    // State tag yang menunggu baris URI berikutnya.
    let mut pending_variant: Option<Vec<(String, String)>> = None;
    let mut pending_duration: Option<f64> = None;
    let mut pending_range: Option<(u64, Option<u64>)> = None;
    // Untuk `#EXT-X-BYTERANGE` tanpa offset: segmen sebelumnya dan ujung
    // rentangnya, kalau URI-nya sama.
    let mut previous: Option<(String, ByteRange)> = None;

    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if line == "#EXTM3U" {
            valid = true;
            continue;
        }
        if !line.starts_with('#') {
            // Baris URI: milik variant yang menunggu, atau sebuah segmen.
            if let Some(attrs) = pending_variant.take() {
                if variants.len() >= MAX_VARIANTS {
                    continue;
                }
                variants.push(build_variant(&base, &attrs, line)?);
            } else if let Some(duration) = pending_duration.take() {
                if segments.len() >= MAX_SEGMENTS {
                    bail!(
                        "playlist memuat lebih dari {MAX_SEGMENTS} segmen; \
                         kemungkinan bukan playlist yang wajar"
                    );
                }
                let url = resolve(&base, line)?;
                let byte_range = match pending_range.take() {
                    Some((length, offset)) => {
                        Some(resolve_byte_range(length, offset, &url, previous.as_ref())?)
                    }
                    None => None,
                };
                previous = byte_range.map(|range| (url.clone(), range));
                segments.push(Segment {
                    url,
                    duration,
                    byte_range,
                    key: current_key.clone(),
                });
                total_duration += duration;
            } else {
                pending_range = None;
            }
            continue;
        }

        // Tag dipisah pada titik dua pertama. `EXT-X-DISCONTINUITY` dan
        // `EXT-X-DISCONTINUITY-SEQUENCE` adalah dua tag berbeda, dan pencocokan
        // berbasis awalan akan menghitung yang kedua sebagai yang pertama.
        let body = &line[1..];
        let (tag, value) = match body.split_once(':') {
            Some((tag, value)) => (tag, value),
            None => (body, ""),
        };
        match tag {
            "EXT-X-STREAM-INF" => {
                saw_stream_inf = true;
                pending_variant = Some(parse_attributes(value));
            }
            "EXT-X-I-FRAME-STREAM-INF" => {
                // Playlist thumbnail untuk scrubbing. Menandainya sebagai
                // master playlist benar, tapi variant-nya tidak boleh dipilih.
                saw_stream_inf = true;
            }
            "EXTINF" => {
                // Bentuknya "#EXTINF:<durasi>," — teks sesudah koma adalah
                // judul, jarang dipakai dan tidak berarti bagi downloader.
                let raw = value.split(',').next().unwrap_or("");
                let seconds = raw.trim().parse::<f64>().ok();
                pending_duration = Some(seconds.filter(is_usable).unwrap_or(0.0));
            }
            "EXT-X-BYTERANGE" => pending_range = Some(parse_byte_range(value)?),
            "EXT-X-ENDLIST" => ended = true,
            "EXT-X-TARGETDURATION" => {
                target_duration = value.trim().parse::<f64>().ok().filter(is_usable);
            }
            "EXT-X-PLAYLIST-TYPE" => {
                let kind = value.trim();
                if !kind.is_empty() {
                    playlist_type = Some(kind.to_string());
                }
            }
            "EXT-X-MAP" => {
                // Init segment fMP4. Tanpa berkas ini hasil penggabungan tidak
                // bisa diputar sama sekali, jadi keberadaannya menentukan
                // ekstensi keluaran.
                let attrs = parse_attributes(value);
                if let Some(uri) = attr(&attrs, "URI") {
                    // Di `#EXT-X-MAP` rentangnya adalah atribut berkutip, dan
                    // tanpa offset artinya dari byte pertama berkas: tidak ada
                    // segmen sebelumnya untuk dilanjutkan.
                    let byte_range = match attr(&attrs, "BYTERANGE") {
                        Some(text) => {
                            let (length, offset) = parse_byte_range(text)?;
                            // RFC 8216 §4.3.2.5: pada `#EXT-X-MAP`, BYTERANGE
                            // tanpa `@offset` dimulai dari byte 0.
                            Some(resolve_byte_range(length, offset.or(Some(0)), uri, None)?)
                        }
                        None => None,
                    };
                    let init = Segment {
                        url: resolve(&base, uri)?,
                        duration: 0.0,
                        byte_range,
                        key: current_key.clone(),
                    };
                    let start = segments.len();
                    // Tag yang belum dipakai satu segmen pun digantikan.
                    if maps
                        .last()
                        .is_some_and(|(used_from, _)| *used_from == start)
                    {
                        maps.pop();
                    }
                    // Banyak encoder mengulang tag yang sama sesudah setiap
                    // discontinuity; itu bukan pergantian header.
                    let repeated = maps
                        .last()
                        .is_some_and(|(_, active)| active.same_source(&init));
                    if !repeated {
                        maps.push((start, init));
                    }
                }
            }
            "EXT-X-KEY" => {
                // Berlaku untuk semua segmen SESUDAH tag ini sampai tag kunci
                // berikutnya. `METHOD=NONE` dilaporkan `parse_key` sebagai
                // `None`, dan artinya sisa playlist tidak terenkripsi — jadi
                // kuncinya harus benar-benar dikosongkan, bukan dibiarkan.
                match parse_key(&base, value)? {
                    Some(key) => {
                        if !keys.contains(&key) {
                            keys.push(key.clone());
                        }
                        current_key = Some(key);
                    }
                    None => current_key = None,
                }
            }
            "EXT-X-MEDIA-SEQUENCE" => media_sequence = parse_media_sequence(value)?,
            "EXT-X-DISCONTINUITY" => discontinuities += 1,
            "EXT-X-MEDIA" => {
                let attrs = parse_attributes(value);
                let has_uri = attr(&attrs, "URI").is_some();
                match attr(&attrs, "TYPE") {
                    Some("AUDIO") if has_uri => external_audio = true,
                    Some("SUBTITLES") if has_uri => external_subtitles = true,
                    _ => {}
                }
            }
            // Tag lain (VERSION, PROGRAM-DATE-TIME, …) tidak memengaruhi cara
            // segmen diunduh.
            _ => {}
        }
    }

    if !valid {
        bail!("bukan playlist HLS: tidak ada baris #EXTM3U");
    }

    if saw_stream_inf {
        return Ok(Playlist::Master(MasterPlaylist {
            variants,
            external_audio,
            external_subtitles,
        }));
    }
    let (init_segment, init_changes) = arrange_inits(maps, &segments);
    Ok(Playlist::Media(MediaPlaylist {
        segments,
        total_duration: round_millis(total_duration),
        target_duration,
        media_sequence,
        ended,
        playlist_type,
        init_segment,
        init_changes,
        keys,
        discontinuities,
    }))
}

/// Pisahkan header utama dari pergantiannya. Lihat
/// [`MediaPlaylist::init_segment`] dan [`MediaPlaylist::init_changes`].
fn arrange_inits(
    mut maps: Vec<(usize, Segment)>,
    segments: &[Segment],
) -> (Option<Segment>, Vec<(usize, Segment)>) {
    if maps.len() > 1 {
        // Header di ujung playlist yang tidak dipakai segmen mana pun.
        maps.retain(|(start, _)| *start < segments.len());
    }
    if maps.len() <= 1 {
        return (maps.pop().map(|(_, init)| init), Vec::new());
    }

    let served = |init: &Segment| -> f64 {
        let mut total = 0.0;
        for (position, (start, candidate)) in maps.iter().enumerate() {
            if candidate.same_source(init) {
                let end = maps
                    .get(position + 1)
                    .map_or(segments.len(), |(next, _)| *next);
                total += segments[*start..end]
                    .iter()
                    .map(|segment| segment.duration)
                    .sum::<f64>();
            }
        }
        total
    };
    let mut main = maps[0].1.clone();
    let mut longest = served(&main);
    for (_, init) in &maps {
        let duration = served(init);
        if duration > longest {
            longest = duration;
            main = init.clone();
        }
    }

    // Header utama sudah di depan berkas; menulisnya dua kali berturut-turut
    // tidak berguna.
    if maps[0].0 == 0 && maps[0].1.same_source(&main) {
        maps.remove(0);
    }
    (Some(main), maps)
}

/// `#EXT-X-MEDIA-SEQUENCE:<n>` — nomor segmen pertama di playlist.
///
/// Angka yang rusak ditolak, bukan dianggap nol: nilai ini adalah IV bawaan
/// setiap segmen yang kuncinya tidak menyebut `IV`. Menebaknya berarti
/// mendekripsi seluruh segmen dengan IV yang salah, dan hasilnya berkas yang
/// tampak utuh ukurannya tapi tidak bisa diputar.
fn parse_media_sequence(value: &str) -> Result<u64> {
    let text = value.trim();
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        bail!("#EXT-X-MEDIA-SEQUENCE bukan angka: {value}");
    }
    let Ok(number) = text.parse::<u64>() else {
        bail!("#EXT-X-MEDIA-SEQUENCE bukan angka: {value}");
    };
    Ok(number)
}

/// Angka durasi yang layak dipakai: hingga dan positif.
///
/// `NaN`/`Infinity` tidak mungkin muncul dari `parse::<f64>()` kecuali lewat
/// literal "NaN"/"inf" di playlist, dan nilai seperti itu akan meracuni
/// penjumlahan durasi sekaligus perhitungan ETA.
fn is_usable(value: &f64) -> bool {
    value.is_finite() && *value > 0.0
}

/// Bulatkan ke milidetik.
///
/// `#EXTINF` dinyatakan sampai tiga desimal, jadi penjumlahan `f64` tanpa
/// pembulatan menghasilkan 12.504999999999999 untuk 5.005 + 4.5 + 3.0 — dan
/// angka itulah yang akan tampil di TUI.
fn round_millis(seconds: f64) -> f64 {
    (seconds * 1000.0).round() / 1000.0
}

fn build_variant(base: &Url, attrs: &[(String, String)], uri: &str) -> Result<Variant> {
    Ok(Variant {
        bandwidth: attr(attrs, "BANDWIDTH")
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(0),
        average_bandwidth: attr(attrs, "AVERAGE-BANDWIDTH")
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(0),
        resolution: attr(attrs, "RESOLUTION").and_then(parse_resolution),
        codecs: attr(attrs, "CODECS").unwrap_or_default().to_string(),
        url: resolve(base, uri)?,
    })
}

/// `#EXT-X-KEY:METHOD=…,URI=…,IV=…`. `METHOD=NONE` mengembalikan `None`:
/// itu penanda bahwa enkripsi dimatikan lagi, bukan sebuah metode.
fn parse_key(base: &Url, value: &str) -> Result<Option<KeyMethod>> {
    let attrs = parse_attributes(value);
    let method = attr(&attrs, "METHOD").unwrap_or("").to_ascii_uppercase();
    match method.as_str() {
        "" | "NONE" => Ok(None),
        "AES-128" => {
            let uri = match attr(&attrs, "URI") {
                Some(uri) => resolve(base, uri)?,
                None => bail!("#EXT-X-KEY METHOD=AES-128 tanpa URI kunci"),
            };
            Ok(Some(KeyMethod::Aes128 {
                uri,
                iv: attr(&attrs, "IV").map(str::to_string),
            }))
        }
        "SAMPLE-AES" | "SAMPLE-AES-CTR" => Ok(Some(KeyMethod::SampleAes)),
        other => Ok(Some(KeyMethod::Other(other.to_string()))),
    }
}

/// `#EXT-X-BYTERANGE:<panjang>[@<offset>]` → `(panjang, offset)`.
///
/// Angka yang rusak ditolak, bukan diabaikan: offset yang salah berarti
/// mengambil byte milik segmen lain, dan itu menghasilkan video yang
/// terpotong di tempat yang tidak bisa ditebak user.
fn parse_byte_range(value: &str) -> Result<(u64, Option<u64>)> {
    let text = value.trim();
    let (length, offset) = match text.split_once('@') {
        Some((length, offset)) => (length, Some(offset)),
        None => (text, None),
    };
    let length = range_number(length, text)?;
    let offset = match offset {
        Some(offset) => Some(range_number(offset, text)?),
        None => None,
    };
    Ok((length, offset))
}

/// Satu angka di dalam `#EXT-X-BYTERANGE`. Pesannya menyebut seluruh tag-nya,
/// karena "bukan angka" saja tidak memberi tahu baris mana yang rusak.
fn range_number(part: &str, whole: &str) -> Result<u64> {
    part.trim()
        .parse::<u64>()
        .with_context(|| format!("#EXT-X-BYTERANGE bukan angka: {whole}"))
}

/// Jadikan `#EXT-X-BYTERANGE` rentang byte mutlak.
///
/// Offset boleh tidak ditulis; artinya "mulai dari byte sesudah sub-range
/// segmen sebelumnya" dan hanya sah kalau URI-nya sama dengan URI segmen
/// sebelumnya (RFC 8216 §4.3.2.2). Menebak untuk URI yang berbeda berarti
/// mengambil byte dari berkas lain, jadi lebih baik gagal dengan pesan.
fn resolve_byte_range(
    length: u64,
    offset: Option<u64>,
    url: &str,
    previous: Option<&(String, ByteRange)>,
) -> Result<ByteRange> {
    if length == 0 {
        bail!("#EXT-X-BYTERANGE dengan panjang 0 tidak bisa diunduh");
    }
    let resolved_offset = match offset {
        Some(offset) => offset,
        None => match previous {
            Some((previous_url, range)) if previous_url == url => range.end(),
            _ => bail!(
                "#EXT-X-BYTERANGE tanpa offset hanya sah untuk segmen yang \
                 melanjutkan URI segmen sebelumnya"
            ),
        },
    };
    if resolved_offset.checked_add(length).is_none() {
        bail!("#EXT-X-BYTERANGE melampaui batas u64");
    }
    Ok(ByteRange {
        offset: resolved_offset,
        length,
    })
}

/// `1920x1080` → `(1920, 1080)`.
fn parse_resolution(text: &str) -> Option<(u32, u32)> {
    let (width, height) = text.trim().split_once('x')?;
    let width = width.trim().parse::<u32>().ok()?;
    let height = height.trim().parse::<u32>().ok()?;
    if width == 0 || height == 0 {
        return None;
    }
    Some((width, height))
}

/// Selesaikan URI (relatif atau absolut) terhadap URL final manifest.
fn resolve(base: &Url, reference: &str) -> Result<String> {
    let trimmed = reference.trim();
    if trimmed.is_empty() {
        bail!("URI kosong di dalam playlist");
    }
    let joined = base
        .join(trimmed)
        .with_context(|| format!("URI tidak bisa diselesaikan terhadap {base}: {trimmed}"))?;
    if !matches!(joined.scheme(), "http" | "https") {
        bail!("URI berskema tidak didukung di dalam playlist: {trimmed}");
    }
    Ok(joined.to_string())
}

/// Parse daftar atribut gaya HLS: `NAME=value,NAME2="a,b"`.
///
/// Nilai boleh dikutip dan boleh mengandung koma — `CODECS` hampir selalu
/// begitu (`"avc1.640028,mp4a.40.2"`), jadi memisahkan dengan `split(',')`
/// akan memotong di tempat yang salah.
fn parse_attributes(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut index = 0;
    // Semua pergeseran di sini memakai offset BYTE yang datang dari `find`,
    // jadi selalu jatuh di batas char: nilai atribut boleh berisi apa saja
    // (`NAME="Indonesia — HD"`), dan memotong di tengah char akan panic.
    while index < text.len() {
        let Some(offset) = text[index..].find('=') else {
            break;
        };
        let eq = index + offset;
        let name = text[index..eq].trim().to_ascii_uppercase();
        let mut cursor = eq + 1;
        let value;
        if text[cursor..].starts_with('"') {
            let rest = &text[cursor + 1..];
            let Some(end) = rest.find('"') else {
                break;
            };
            value = rest[..end].to_string();
            cursor += 1 + end + 1;
        } else {
            let rest = &text[cursor..];
            let end = rest.find(',').unwrap_or(rest.len());
            value = rest[..end].trim().to_string();
            cursor += end;
        }
        if !name.is_empty() {
            out.push((name, value));
        }
        let bytes = text.as_bytes();
        while matches!(bytes.get(cursor), Some(b',') | Some(b' ')) {
            cursor += 1;
        }
        index = cursor;
    }
    out
}

fn attr<'a>(attrs: &'a [(String, String)], name: &str) -> Option<&'a str> {
    attrs
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.as_str())
        .filter(|value| !value.is_empty())
}

// ═══════════════════════════════════════════
//  PEMILIHAN KUALITAS
// ═══════════════════════════════════════════

/// Pilih kualitas yang akan diunduh.
///
/// Default-nya yang bitrate-nya paling tinggi — lihat [`rate_basis`] untuk
/// satuan mana yang dipakai dan kenapa. User menekan tombol unduh untuk mendapat
/// kualitas terbaik yang ditawarkan halaman.
///
/// `max_bandwidth` membatasi pilihan itu, misalnya untuk menghemat kuota, dan
/// kalau tidak ada variant yang masuk batas, yang terdekat dari bawah dipakai —
/// menolak seluruh unduhan karena batasnya keketatan lebih menyebalkan daripada
/// memberi kualitas sedikit di bawahnya.
pub fn pick_variant(variants: &[Variant], max_bandwidth: Option<u64>) -> Option<&Variant> {
    let by_average = rate_basis(variants);
    // Variant tanpa bitrate maupun RESOLUTION tidak memberi dasar memilih apa
    // pun; memakainya berarti menebak.
    let mut usable: Vec<&Variant> = variants
        .iter()
        .filter(|variant| variant.rate(by_average) > 0 || variant.resolution.is_some())
        .collect();
    if usable.is_empty() {
        return None;
    }
    // Diurutkan naik. Bitrate lebih dulu, tinggi gambar sebagai pemecah seri:
    // master playlist kadang memuat dua entri dengan bitrate sama (profil codec
    // berbeda, atau sisa encoding lama), dan tanpa pemecah seri yang terpilih
    // adalah yang kebetulan muncul terakhir — pilihan yang tidak bisa
    // dijelaskan ke user.
    usable.sort_by_key(|v| (v.rate(by_average), v.height()));
    let affordable = match max_bandwidth {
        Some(limit) => usable
            .iter()
            .filter(|v| v.rate(by_average) <= limit)
            .count(),
        None => usable.len(),
    };
    if affordable > 0 {
        Some(usable[affordable - 1])
    } else {
        // Tidak ada yang masuk batas: yang paling kecil tetap diambil.
        Some(usable[0])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MASTER: &str = "\
#EXTM3U
#EXT-X-STREAM-INF:BANDWIDTH=1280000,AVERAGE-BANDWIDTH=1100000,RESOLUTION=640x360,CODECS=\"avc1.64001e,mp4a.40.2\"
low/index.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=5000000,RESOLUTION=1920x1080,CODECS=\"avc1.640028,mp4a.40.2\"
/hls/high.m3u8
";

    const MEDIA: &str = "\
#EXTM3U
#EXT-X-VERSION:3
#EXT-X-TARGETDURATION:6
#EXT-X-PLAYLIST-TYPE:VOD
#EXT-X-MAP:URI=\"init.mp4\"
#EXT-X-DISCONTINUITY-SEQUENCE:0
#EXTINF:5.005,
seg-00001.m4s
#EXTINF:4.5,
seg-00002.m4s
#EXT-X-DISCONTINUITY
#EXTINF:3.0,
seg-00003.m4s
#EXT-X-ENDLIST
";

    fn media(text: &str) -> MediaPlaylist {
        match parse_playlist(text, "https://cdn.test/hls/index.m3u8").expect("playlist sah") {
            Playlist::Media(playlist) => playlist,
            Playlist::Master(_) => panic!("diharapkan media playlist"),
        }
    }

    /// Rentang byte untuk assertion: `range(offset, length)`.
    fn range(offset: u64, length: u64) -> ByteRange {
        ByteRange { offset, length }
    }

    /// Parse playlist yang HARUS ditolak, dan kembalikan alasannya.
    fn rejected(text: &str) -> anyhow::Error {
        parse_playlist(text, "https://cdn.test/hls/index.m3u8").expect_err("playlist harus ditolak")
    }

    fn master(text: &str) -> MasterPlaylist {
        match parse_playlist(text, "https://cdn.test/hls/master.m3u8").expect("playlist sah") {
            Playlist::Master(playlist) => playlist,
            Playlist::Media(_) => panic!("diharapkan master playlist"),
        }
    }

    // ── pengenalan manifest ────────────────────────────────────────────

    #[test]
    fn manifest_recognized_from_content_type_first() {
        // Situs besar jarang menaruh .m3u8 di URL-nya.
        assert_eq!(
            manifest_kind("application/vnd.apple.mpegurl", "https://a.test/m"),
            Some(Kind::Hls)
        );
        assert_eq!(
            manifest_kind("Application/X-MpegURL", "https://a.test/m"),
            Some(Kind::Hls)
        );
        assert_eq!(
            manifest_kind("application/dash+xml", "https://a.test/m"),
            Some(Kind::Dash)
        );
    }

    #[test]
    fn manifest_recognized_from_path_when_content_type_lies() {
        // text/plain untuk .m3u8 sering terjadi; menyerah di sini berarti DLM
        // menyimpan playlist sebagai berkas teks.
        assert_eq!(
            manifest_kind("text/plain", "https://a.test/live/index.m3u8"),
            Some(Kind::Hls)
        );
        assert_eq!(
            manifest_kind("", "https://a.test/manifest.mpd"),
            Some(Kind::Dash)
        );
        assert_eq!(
            manifest_kind("text/html", "https://a.test/x.m3u"),
            Some(Kind::Hls)
        );
    }

    #[test]
    fn plain_media_is_not_a_manifest() {
        assert_eq!(manifest_kind("video/mp4", "https://a.test/f.mp4"), None);
        assert_eq!(manifest_kind("video/mp2t", "https://a.test/s.ts"), None);
        assert_eq!(manifest_kind("text/html", "https://a.test/f.mp4"), None);
        assert_eq!(manifest_kind("", "https://a.test/api/status"), None);
        // .ts di URL bukan manifest walau Content-Type-nya kosong.
        assert_eq!(manifest_kind("", "https://a.test/app.ts"), None);
    }

    #[test]
    fn broken_url_does_not_panic() {
        assert_eq!(manifest_kind("video/mp4", "bukan url"), None);
        assert_eq!(manifest_kind("", "bukan url"), None);
    }

    // ── master playlist ────────────────────────────────────────────────

    #[test]
    fn master_playlist_lists_variants_with_absolute_urls() {
        let playlist = master(MASTER);
        assert_eq!(playlist.variants.len(), 2);
        assert_eq!(playlist.variants[0].bandwidth, 1_280_000);
        assert_eq!(playlist.variants[0].average_bandwidth, 1_100_000);
        assert_eq!(playlist.variants[0].resolution, Some((640, 360)));
        assert_eq!(playlist.variants[0].height(), 360);
        // URI relatif diselesaikan terhadap direktori manifest.
        assert_eq!(
            playlist.variants[0].url,
            "https://cdn.test/hls/low/index.m3u8"
        );
        // URI absolut-root menghormati akar host.
        assert_eq!(playlist.variants[1].url, "https://cdn.test/hls/high.m3u8");
        assert!(!playlist.external_audio);
    }

    #[test]
    fn codecs_attribute_survives_its_own_comma() {
        let playlist = master(MASTER);
        assert_eq!(playlist.variants[0].codecs, "avc1.64001e,mp4a.40.2");
        assert_eq!(playlist.variants[1].codecs, "avc1.640028,mp4a.40.2");
    }

    #[test]
    fn external_audio_rendition_is_flagged() {
        let text = "\
#EXTM3U
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a1\",NAME=\"English\",URI=\"audio/en.m3u8\"
#EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID=\"s1\",NAME=\"ID\",URI=\"subs/id.m3u8\"
#EXT-X-STREAM-INF:BANDWIDTH=2000000,AUDIO=\"a1\",SUBTITLES=\"s1\"
video.m3u8
";
        let playlist = master(text);
        assert!(playlist.external_audio);
        assert!(playlist.external_subtitles);
        assert_eq!(playlist.variants.len(), 1);
    }

    #[test]
    fn closed_captions_without_uri_are_not_external_audio() {
        // CLOSED-CAPTIONS menunjuk ke muxed CC di dalam video, bukan playlist
        // audio terpisah — menandainya sebagai "audio terpisah" akan menolak
        // unduhan yang sebenarnya bisa dijalankan.
        let text = "\
#EXTM3U
#EXT-X-MEDIA:TYPE=CLOSED-CAPTIONS,GROUP-ID=\"cc\",NAME=\"CC\",LANGUAGE=\"en\"
#EXT-X-STREAM-INF:BANDWIDTH=900000,CLOSED-CAPTIONS=\"cc\"
video.m3u8
";
        let playlist = master(text);
        assert!(!playlist.external_audio);
    }

    #[test]
    fn iframe_playlist_is_master_but_not_a_variant() {
        let text = "\
#EXTM3U
#EXT-X-I-FRAME-STREAM-INF:BANDWIDTH=100000,URI=\"iframe.m3u8\"
#EXT-X-STREAM-INF:BANDWIDTH=900000
video.m3u8
";
        let playlist = master(text);
        assert_eq!(playlist.variants.len(), 1);
        assert_eq!(playlist.variants[0].bandwidth, 900_000);
    }

    #[test]
    fn variant_count_is_capped() {
        let mut text = String::from("#EXTM3U\n");
        for index in 0..60 {
            let bandwidth = (index + 1) * 1000;
            text.push_str(&format!("#EXT-X-STREAM-INF:BANDWIDTH={bandwidth}\n"));
            text.push_str(&format!("v{index}.m3u8\n"));
        }
        assert_eq!(master(&text).variants.len(), MAX_VARIANTS);
    }

    // ── media playlist ─────────────────────────────────────────────────

    #[test]
    fn media_playlist_counts_segments_and_duration() {
        let playlist = media(MEDIA);
        assert_eq!(playlist.segments.len(), 3);
        // 5.005 + 4.5 + 3.0 = 12.505, bukan 12.504999999999999.
        assert_eq!(playlist.total_duration, 12.505);
        assert_eq!(playlist.target_duration, Some(6.0));
        assert_eq!(playlist.playlist_type.as_deref(), Some("VOD"));
        assert!(playlist.ended);
        assert_eq!(playlist.segments[0].duration, 5.005);
        assert_eq!(
            playlist.segments[0].url,
            "https://cdn.test/hls/seg-00001.m4s"
        );
    }

    #[test]
    fn discontinuity_sequence_is_not_counted_as_discontinuity() {
        // MEDIA punya #EXT-X-DISCONTINUITY-SEQUENCE:0 dan satu
        // #EXT-X-DISCONTINUITY. Pencocokan berbasis awalan akan menghitung dua.
        assert_eq!(media(MEDIA).discontinuities, 1);
    }

    #[test]
    fn init_segment_makes_the_output_fmp4() {
        let playlist = media(MEDIA);
        assert!(playlist.is_fmp4());
        assert_eq!(playlist.output_extension(), "mp4");
        let init = playlist.init_segment.expect("ada #EXT-X-MAP");
        assert_eq!(init.url, "https://cdn.test/hls/init.mp4");
    }

    /// Nama berkas header utama, lalu `indeks:nama` tiap pergantiannya.
    fn inits(playlist: &MediaPlaylist) -> (String, Vec<String>) {
        let name = |segment: &Segment| segment.url.rsplit('/').next().unwrap().to_string();
        (
            name(playlist.init_segment.as_ref().expect("ada #EXT-X-MAP")),
            playlist
                .init_changes
                .iter()
                .map(|(start, init)| format!("{start}:{}", name(init)))
                .collect(),
        )
    }

    #[test]
    fn every_init_segment_is_kept_with_the_segments_it_describes() {
        // Iklan pembuka punya header sendiri. Dulu hanya `film.mp4` yang
        // terbawa, dan segmen iklannya tidak bisa diurai.
        let playlist = media(
            "#EXTM3U\n#EXT-X-MAP:URI=\"iklan.mp4\"\n#EXTINF:5,\na0.m4s\n\
             #EXT-X-DISCONTINUITY\n#EXT-X-MAP:URI=\"film.mp4\"\n#EXTINF:6,\nf0.m4s\n\
             #EXTINF:6,\nf1.m4s\n#EXT-X-DISCONTINUITY\n#EXT-X-MAP:URI=\"iklan.mp4\"\n\
             #EXTINF:5,\na1.m4s\n#EXT-X-ENDLIST\n",
        );
        let (main, changes) = inits(&playlist);
        // Yang di depan milik isi terpanjang: pemutar umumnya hanya membaca
        // header pertama.
        assert_eq!(main, "film.mp4");
        assert_eq!(changes, ["0:iklan.mp4", "1:film.mp4", "3:iklan.mp4"]);
        assert!(playlist.describe().contains("header fMP4 berganti"));
    }

    #[test]
    fn a_repeated_or_unused_init_segment_is_not_a_change() {
        let playlist = media(
            "#EXTM3U\n#EXT-X-MAP:URI=\"lama.mp4\"\n#EXT-X-MAP:URI=\"a.mp4\"\n\
             #EXTINF:6,\ns0.m4s\n#EXT-X-DISCONTINUITY\n#EXT-X-MAP:URI=\"a.mp4\"\n\
             #EXTINF:6,\ns1.m4s\n#EXT-X-MAP:URI=\"sisa.mp4\"\n#EXT-X-ENDLIST\n",
        );
        assert_eq!(inits(&playlist), ("a.mp4".to_string(), vec![]));
    }

    #[test]
    fn plain_mpeg_ts_playlist_outputs_ts() {
        let playlist = media("#EXTM3U\n#EXTINF:2,\na.ts\n#EXT-X-ENDLIST\n");
        assert!(!playlist.is_fmp4());
        assert_eq!(playlist.output_extension(), "ts");
    }

    #[test]
    fn live_playlist_has_no_end_marker() {
        let playlist = media("#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXTINF:2,\na.ts\n");
        assert!(!playlist.ended);
        assert_eq!(playlist.playlist_type, None);
    }

    #[test]
    fn carriage_returns_are_tolerated() {
        let text = "#EXTM3U\r\n#EXTINF:2,\r\na.ts\r\n#EXT-X-ENDLIST\r\n";
        let playlist = media(text);
        assert_eq!(playlist.segments.len(), 1);
        assert!(playlist.ended);
        assert_eq!(playlist.segments[0].url, "https://cdn.test/hls/a.ts");
    }

    #[test]
    fn a_playlist_without_extm3u_is_rejected() {
        let error = parse_playlist("<html><body>404</body></html>", "https://cdn.test/x.m3u8")
            .expect_err("HTML bukan playlist");
        assert!(error.to_string().contains("#EXTM3U"), "{error}");
    }

    #[test]
    fn segment_count_is_capped() {
        let mut text = String::from("#EXTM3U\n");
        for index in 0..(MAX_SEGMENTS + 2) {
            text.push_str("#EXTINF:1,\n");
            text.push_str(&format!("s{index}.ts\n"));
        }
        let error =
            parse_playlist(&text, "https://cdn.test/i.m3u8").expect_err("playlist terlalu panjang");
        assert!(error.to_string().contains("segmen"), "{error}");
    }

    #[test]
    fn relative_urls_resolve_against_the_final_manifest_url() {
        // Sesudah redirect, URI relatif harus diselesaikan terhadap URL final —
        // bukan terhadap URL asal yang bisa berada di host lain. Tiga bentuk URI
        // diuji sekaligus karena ketiganya muncul di playlist sungguhan: relatif
        // terhadap DIREKTORI manifest, mutlak dari root host, dan relatif biasa.
        // Query string URL final dibuang dalam ketiga kasus.
        let playlist = match parse_playlist(
            "#EXTM3U\n#EXTINF:2,\n../seg/a.ts\n#EXTINF:2,\n/mutlak/b.ts\n#EXTINF:2,\nc.ts\n",
            "https://cdn.test/hls/vod/index.m3u8?token=abc",
        )
        .expect("playlist sah")
        {
            Playlist::Media(playlist) => playlist,
            Playlist::Master(_) => panic!("diharapkan media playlist"),
        };
        let segmen = &playlist.segments;
        assert_eq!(segmen.len(), 3);
        assert_eq!(segmen[0].url, "https://cdn.test/hls/seg/a.ts");
        assert_eq!(segmen[1].url, "https://cdn.test/mutlak/b.ts");
        assert_eq!(segmen[2].url, "https://cdn.test/hls/vod/c.ts");
    }

    #[test]
    fn garbage_input_never_panics() {
        for text in [
            "",
            "#EXTM3U\n#EXTINF:\n",
            "#EXTM3U\n#EXT-X-STREAM-INF:\n\n",
            "#EXTM3U\n#EXT-X-TARGETDURATION:abc\n#EXTINF:NaN,\na.ts\n",
            "#EXTM3U\n#EXT-X-KEY:METHOD=\n",
            "#EXTM3U\n#EXT-X-MAP:\n",
            "\u{0}\u{1}\u{2}",
            "#EXTM3U\n#EXTINF:inf,\na.ts\n",
        ] {
            let _ = parse_playlist(text, "https://cdn.test/i.m3u8");
        }
        // Kasus yang benar-benar harus gagal, gagal dengan pesan.
        assert!(parse_playlist("", "https://cdn.test/i.m3u8").is_err());
        // Durasi tak terbaca jadi 0, bukan NaN yang meracuni penjumlahan.
        let playlist = media("#EXTM3U\n#EXTINF:NaN,\na.ts\n#EXTINF:inf,\nb.ts\n");
        assert_eq!(playlist.segments.len(), 2);
        assert_eq!(playlist.total_duration, 0.0);
        assert!(playlist.total_duration.is_finite());
    }

    // ── atribut ────────────────────────────────────────────────────────

    #[test]
    fn attributes_are_case_folded_and_quote_aware() {
        let attrs = parse_attributes("bandwidth=1000,CODECS=\"a,b\",NAME=\"x\"");
        assert_eq!(attr(&attrs, "BANDWIDTH"), Some("1000"));
        assert_eq!(attr(&attrs, "CODECS"), Some("a,b"));
        assert_eq!(attr(&attrs, "NAME"), Some("x"));
        assert_eq!(attr(&attrs, "MISSING"), None);
    }

    #[test]
    fn empty_attribute_value_reads_as_absent() {
        let attrs = parse_attributes("RESOLUTION=,BANDWIDTH=1");
        assert_eq!(attr(&attrs, "RESOLUTION"), None);
        assert_eq!(attr(&attrs, "BANDWIDTH"), Some("1"));
    }

    #[test]
    fn unterminated_quote_does_not_run_off_the_end() {
        let attrs = parse_attributes("A=\"b");
        assert!(attrs.is_empty());
    }

    #[test]
    fn resolution_parsing_rejects_nonsense() {
        assert_eq!(parse_resolution("1920x1080"), Some((1920, 1080)));
        assert_eq!(parse_resolution(" 640 x 360 "), Some((640, 360)));
        assert_eq!(parse_resolution("0x100"), None);
        assert_eq!(parse_resolution("lebar"), None);
        assert_eq!(parse_resolution("1920x"), None);
    }

    // ── enkripsi ───────────────────────────────────────────────────────

    #[test]
    fn aes_128_key_is_reported_with_its_uri() {
        let text = "\
#EXTM3U
#EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\",IV=0x00000000000000000000000000000001
#EXTINF:4,
a.ts
#EXT-X-ENDLIST
";
        let playlist = media(text);
        assert!(playlist.encrypted());
        match &playlist.keys[0] {
            KeyMethod::Aes128 { uri, iv } => {
                assert_eq!(uri, "https://cdn.test/hls/key.bin");
                assert!(iv.is_some());
            }
            other => panic!("diharapkan AES-128, dapat {other:?}"),
        }

        // Yang dicetak ke log dipotong; yang di struct tetap utuh karena
        // itulah yang benar-benar diminta ke server kunci.
        let uri_panjang = format!("https://kunci.test/k?token={}", "t".repeat(120));
        let teks = KeyMethod::Aes128 {
            uri: uri_panjang.clone(),
            iv: None,
        }
        .describe();
        assert!(teks.contains('…'), "URI panjang harus dipotong: {teks}");
        assert!(
            teks.len() < uri_panjang.len(),
            "yang tercetak harus lebih pendek dari aslinya: {teks}"
        );
        assert!(
            !teks.contains(&"t".repeat(60)),
            "token sesinya ikut tercetak utuh: {teks}"
        );
    }

    #[test]
    fn sample_aes_is_distinguished_from_plain_aes() {
        // SAMPLE-AES mengenkripsi sebagian NAL unit saja: dekripsi CBC atas
        // seluruh segmen akan menghasilkan berkas rusak, jadi keduanya harus
        // dibedakan sejak parse.
        let text = "#EXTM3U\n#EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"skd://k\"\n#EXTINF:4,\na.ts\n";
        let playlist = media(text);
        assert_eq!(playlist.keys, vec![KeyMethod::SampleAes]);
    }

    #[test]
    fn method_none_is_not_encryption() {
        let text = "\
#EXTM3U
#EXT-X-KEY:METHOD=AES-128,URI=\"k\"
#EXT-X-KEY:METHOD=NONE
#EXTINF:4,
a.ts
";
        let playlist = media(text);
        assert_eq!(playlist.keys.len(), 1);
    }

    #[test]
    fn key_without_uri_is_an_error_not_a_silent_skip() {
        let text = "#EXTM3U\n#EXT-X-KEY:METHOD=AES-128\n#EXTINF:4,\na.ts\n";
        assert!(parse_playlist(text, "https://cdn.test/i.m3u8").is_err());
    }

    #[test]
    fn repeated_identical_keys_are_stored_once() {
        let text = "\
#EXTM3U
#EXT-X-KEY:METHOD=AES-128,URI=\"k\"
#EXTINF:4,
a.ts
#EXT-X-KEY:METHOD=AES-128,URI=\"k\"
#EXTINF:4,
b.ts
";
        assert_eq!(media(text).keys.len(), 1);
    }

    // ── pemilihan kualitas ─────────────────────────────────────────────

    #[test]
    fn highest_bandwidth_wins_by_default() {
        let playlist = master(MASTER);
        let picked = pick_variant(&playlist.variants, None).expect("ada variant");
        assert_eq!(picked.bandwidth, 5_000_000);
    }

    #[test]
    fn bandwidth_limit_picks_the_best_under_it() {
        let playlist = master(MASTER);
        let picked = pick_variant(&playlist.variants, Some(2_000_000)).expect("ada variant");
        assert_eq!(picked.bandwidth, 1_280_000);
    }

    #[test]
    fn a_limit_below_every_variant_falls_back_to_the_smallest() {
        // Menolak seluruh unduhan karena batasnya keketatan lebih menyebalkan
        // daripada memberi kualitas terendah.
        let playlist = master(MASTER);
        let picked = pick_variant(&playlist.variants, Some(1)).expect("ada variant");
        assert_eq!(picked.bandwidth, 1_280_000);
    }

    #[test]
    fn variants_without_bandwidth_are_still_picked_by_resolution() {
        let text = "\
#EXTM3U
#EXT-X-STREAM-INF:RESOLUTION=640x360
low.m3u8
#EXT-X-STREAM-INF:RESOLUTION=1920x1080
high.m3u8
";
        let playlist = master(text);
        let picked = pick_variant(&playlist.variants, None).expect("ada variant");
        assert_eq!(picked.height(), 1080);
    }

    #[test]
    fn average_bandwidth_beats_a_higher_peak_on_a_worse_picture() {
        // Kasus nyata encoder VBR: 720p dengan puncak 7 Mbps (scene kompleks
        // sebentar saja) melawan 1080p yang puncaknya 5 Mbps. Mengurutkan lewat
        // BANDWIDTH memilih 720p — berkas lebih besar untuk gambar lebih kecil,
        // tanpa satu pun pesan yang menjelaskan kenapa.
        let text = "\
#EXTM3U
#EXT-X-STREAM-INF:BANDWIDTH=7000000,AVERAGE-BANDWIDTH=2600000,RESOLUTION=1280x720
noisy-720p.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=5000000,AVERAGE-BANDWIDTH=4800000,RESOLUTION=1920x1080
clean-1080p.m3u8
";
        let playlist = master(text);
        assert!(rate_basis(&playlist.variants));
        assert_eq!(playlist.variants[0].rate(true), 2_600_000);
        assert_eq!(playlist.variants[1].rate(true), 4_800_000);
        let picked = pick_variant(&playlist.variants, None).expect("ada variant");
        assert_eq!(picked.height(), 1080);
        // Batas kuota juga diukur dengan satuan yang sama.
        let cheap = pick_variant(&playlist.variants, Some(3_000_000)).expect("ada variant");
        assert_eq!(cheap.height(), 720);
    }

    #[test]
    fn the_quality_label_names_the_number_that_was_used_to_pick_it() {
        // Label inilah yang dilihat user di TUI, jadi satuannya harus angka
        // yang benar-benar dipakai memilih — bukan angka lain yang kebetulan
        // juga ada di playlist.
        let playlist = master(MASTER);
        let by_average = rate_basis(&playlist.variants);
        // v1 tidak menyebut AVERAGE-BANDWIDTH, jadi seluruh peringkat (dan
        // seluruh label) kembali ke puncak.
        assert!(!by_average);
        let rendah = &playlist.variants[0];
        let tinggi = &playlist.variants[1];
        assert_eq!(rendah.summarize(by_average), "640x360 @ 1280 kbps");
        assert_eq!(tinggi.summarize(by_average), "1920x1080 @ 5000 kbps");

        let text = "\
#EXTM3U
#EXT-X-STREAM-INF:BANDWIDTH=7000000,AVERAGE-BANDWIDTH=2600000,RESOLUTION=1280x720
noisy-720p.m3u8
";
        let average = master(text);
        assert!(rate_basis(&average.variants));
        // Puncaknya 7000 kbps, tapi yang dipakai memilih — dan yang disebut di
        // label — rata-ratanya.
        assert_eq!(
            average.variants[0].summarize(true),
            "1280x720 @ 2600 kbps rata-rata"
        );
    }

    #[test]
    fn peak_bandwidth_ranks_variants_that_declare_no_average() {
        // AVERAGE-BANDWIDTH opsional; tanpa itu BANDWIDTH satu-satunya dasar.
        let text = "\
#EXTM3U
#EXT-X-STREAM-INF:BANDWIDTH=1200000,RESOLUTION=640x360
low.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=4500000,RESOLUTION=1920x1080
high.m3u8
";
        let playlist = master(text);
        assert!(!rate_basis(&playlist.variants));
        let picked = pick_variant(&playlist.variants, None).expect("ada variant");
        assert_eq!(picked.bandwidth, 4_500_000);
    }

    #[test]
    fn one_missing_average_puts_the_whole_playlist_back_on_peak() {
        // 1080p jujur menyebut rata-rata; 720p hanya menyebut puncak. Kalau
        // keduanya dibandingkan apa adanya, variant yang kebetulan jujur kalah
        // oleh puncak lawannya — jadi seluruh playlist kembali ke puncak, dan
        // log menyebut angka puncak untuk keduanya (bukan campuran).
        let text = "\
#EXTM3U
#EXT-X-STREAM-INF:BANDWIDTH=7000000,RESOLUTION=1280x720
noisy-720p.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=5000000,AVERAGE-BANDWIDTH=4800000,RESOLUTION=1920x1080
clean-1080p.m3u8
";
        let playlist = master(text);
        assert!(!rate_basis(&playlist.variants));
        let chosen = pick_variant(&playlist.variants, None);
        assert_eq!(chosen.expect("ada variant").height(), 720);
        let detail = playlist.describe(chosen);
        assert!(detail.contains("@ 7000 kbps"), "{detail}");
        assert!(detail.contains("@ 5000 kbps"), "{detail}");
        assert!(!detail.contains("rata-rata"), "{detail}");
    }

    #[test]
    fn an_empty_master_has_nothing_to_pick() {
        assert!(pick_variant(&[], None).is_none());
        assert!(pick_variant(&[], Some(1000)).is_none());
    }

    // ── #EXT-X-BYTERANGE ───────────────────────────────────────────────

    /// Satu berkas besar dipotong tiga segmen; yang kedua tanpa offset.
    const SHARED_FILE: &str = "\
#EXTM3U
#EXT-X-TARGETDURATION:6
#EXT-X-PLAYLIST-TYPE:VOD
#EXTINF:6.0,
#EXT-X-BYTERANGE:4@0
movie.ts
#EXTINF:6.0,
#EXT-X-BYTERANGE:6
movie.ts
#EXTINF:6.0,
#EXT-X-BYTERANGE:4@10
movie.ts
#EXT-X-ENDLIST
";

    #[test]
    fn byte_ranges_are_absolute_and_can_continue_from_the_previous_one() {
        let playlist = media(SHARED_FILE);
        let ranges: Vec<ByteRange> = playlist
            .segments
            .iter()
            .map(|segment| segment.byte_range.expect("ada rentang"))
            .collect();
        // Offset eksplisit, lalu lanjutan tanpa offset (0 + 4), lalu eksplisit
        // lagi. Angka-angka ini yang jadi header Range, jadi salah satu byte
        // berarti segmen kehilangan awal atau memakan ujung tetangganya.
        assert_eq!(ranges[0], range(0, 4));
        assert_eq!(ranges[1], range(4, 6));
        assert_eq!(ranges[2], range(10, 4));
        // Ketiga segmen menunjuk URL yang SAMA — itulah sebabnya rentangnya
        // wajib dikirim; tanpa itu berkasnya diunduh tiga kali penuh.
        for segment in &playlist.segments {
            assert!(segment.url.ends_with("movie.ts"), "{}", segment.url);
        }
    }

    #[test]
    fn the_range_header_is_inclusive_on_both_ends() {
        let satu = range(0, 1);
        assert_eq!(satu.header_value(), "bytes=0-0");
        let tengah = range(4, 6);
        assert_eq!(tengah.header_value(), "bytes=4-9");
    }

    #[test]
    fn a_range_without_offset_needs_the_same_uri_before_it() {
        let text = "\
#EXTM3U
#EXTINF:6.0,
#EXT-X-BYTERANGE:4@0
a.ts
#EXTINF:6.0,
#EXT-X-BYTERANGE:6
b.ts
";
        let error = rejected(text);
        assert!(error.to_string().contains("BYTERANGE"), "{error:#}");
    }

    #[test]
    fn the_first_segment_has_nothing_to_continue_from() {
        let text = "#EXTM3U\n#EXTINF:6.0,\n#EXT-X-BYTERANGE:4\na.ts\n";
        let error = rejected(text);
        assert!(error.to_string().contains("BYTERANGE"), "{error:#}");
    }

    #[test]
    fn a_broken_range_is_refused_instead_of_guessed() {
        // Setiap nilai ini pernah muncul di playlist rusak. Menebak angka
        // berarti mengambil byte milik segmen lain dan menghasilkan video yang
        // patah di tempat yang tidak bisa ditebak user.
        for value in ["abc", "4@", "@10", "0", "-4", "4@abc"] {
            let text = format!("#EXTM3U\n#EXTINF:6.0,\n#EXT-X-BYTERANGE:{value}\na.ts\n");
            let error = rejected(&text);
            assert!(
                error.to_string().contains("BYTERANGE"),
                "{value}: {error:#}"
            );
        }
    }

    #[test]
    fn init_segment_byterange_without_offset_defaults_to_zero() {
        let text = "\
#EXTM3U
#EXT-X-MAP:URI=\"movie.mp4\",BYTERANGE=\"720\"
#EXTINF:6.0,
#EXT-X-BYTERANGE:4@720
movie.mp4
#EXT-X-ENDLIST
";
        let playlist = media(text);
        let init = playlist.init_segment.expect("ada #EXT-X-MAP");
        assert_eq!(
            init.byte_range,
            Some(ByteRange {
                offset: 0,
                length: 720,
            })
        );
    }

    #[test]
    fn byterange_overflow_is_rejected() {
        let text = format!(
            "#EXTM3U\n#EXTINF:6.0,\n#EXT-X-BYTERANGE:10@{}\nmovie.mp4\n",
            u64::MAX - 5
        );
        let error = parse_playlist(&text, "https://cdn.test/i.m3u8").unwrap_err();
        assert!(error.to_string().contains("u64"), "{error:#}");
    }

    #[test]
    fn resolve_rejects_non_http_schemes() {
        let text = "#EXTM3U\n#EXTINF:6.0,\nfile:///etc/passwd\n";
        let error = parse_playlist(text, "https://cdn.test/i.m3u8").unwrap_err();
        assert!(error.to_string().contains("skema"), "{error:#}");

        let key_text =
            "#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI=\"ftp://evil.test/k\"\n#EXTINF:6.0,\na.ts\n";
        let error = parse_playlist(key_text, "https://cdn.test/i.m3u8").unwrap_err();
        assert!(error.to_string().contains("skema"), "{error:#}");
    }

    #[test]
    fn parse_iv_and_media_sequence_reject_plus_sign() {
        assert!(parse_iv("0x+1").is_err());
        assert!(parse_iv("+1").is_err());
        let text = "#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:+5\n#EXTINF:6.0,\na.ts\n";
        assert!(parse_playlist(text, "https://cdn.test/i.m3u8").is_err());
    }

    #[test]
    fn the_init_segment_can_carry_its_own_range() {
        let text = "\
#EXTM3U
#EXT-X-MAP:URI=\"movie.mp4\",BYTERANGE=\"800@0\"
#EXTINF:6.0,
#EXT-X-BYTERANGE:4@800
movie.mp4
#EXT-X-ENDLIST
";
        let playlist = media(text);
        let init = playlist.init_segment.expect("ada init segment");
        assert_eq!(init.byte_range, Some(range(0, 800)));
        assert_eq!(playlist.segments[0].byte_range, Some(range(800, 4)));
    }

    #[test]
    fn the_summary_says_when_segments_share_a_file() {
        // Perubahan cara ambil (header Range wajib) harus terlihat di log.
        let detail = media(SHARED_FILE).describe();
        assert!(detail.contains("#EXT-X-BYTERANGE"), "{detail}");
        assert!(!media(MEDIA).describe().contains("BYTERANGE"));
    }

    // ── ringkasan & alasan penolakan ───────────────────────────────────

    #[test]
    fn master_description_lists_every_quality_and_says_which_one_is_taken() {
        let playlist = master(MASTER);
        let chosen = pick_variant(&playlist.variants, None);
        let detail = playlist.describe(chosen);
        // Kedua kualitas terdaftar, tinggi lebih dulu.
        assert!(detail.starts_with("2 kualitas: "), "{detail}");
        assert!(detail.contains("1920x1080 @ 5000"), "{detail}");
        assert!(detail.contains("640x360 @ 1280"), "{detail}");
        // Yang terpilih disebut eksplisit, lengkap dengan codec-nya.
        assert!(detail.contains("dipilih 1920x1080"), "{detail}");
        assert!(detail.contains("avc1.640028"), "{detail}");
        // Codec hanya muncul sekali: daftar panjang yang terpotong batas log
        // akan kehilangan kualitas di ujung bawah.
        assert_eq!(detail.matches("avc1").count(), 1, "{detail}");
    }

    #[test]
    fn the_description_says_when_the_average_is_the_basis() {
        let text = "\
#EXTM3U
#EXT-X-STREAM-INF:BANDWIDTH=2000000,AVERAGE-BANDWIDTH=1100000,RESOLUTION=640x360
low.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=6000000,AVERAGE-BANDWIDTH=4800000,RESOLUTION=1920x1080
high.m3u8
";
        let playlist = master(text);
        let chosen = pick_variant(&playlist.variants, None);
        let detail = playlist.describe(chosen);
        // Angka yang ditampilkan adalah angka yang dipakai memilih, dan
        // disebut rata-rata supaya user tidak mencocokkannya dengan BANDWIDTH.
        assert!(detail.contains("1080 @ 4800 kbps rata-rata"), "{detail}");
        assert!(detail.contains("360 @ 1100 kbps rata-rata"), "{detail}");
        assert!(detail.contains("dipilih 1920x1080"), "{detail}");
        assert_eq!(chosen.expect("ada variant").height(), 1080);
    }

    #[test]
    fn master_description_keeps_the_external_tracks_and_a_missing_pick() {
        let text = "\
#EXTM3U
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",NAME=\"Indonesia\",URI=\"audio/id.m3u8\"
#EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID=\"s\",NAME=\"ID\",URI=\"sub/id.m3u8\"
#EXT-X-STREAM-INF:BANDWIDTH=2000000,AUDIO=\"a\",SUBTITLES=\"s\"
video.m3u8
";
        let playlist = master(text);
        assert!(playlist.external_audio);
        assert!(playlist.external_subtitles);
        let detail = playlist.describe(None);
        assert!(detail.contains("audio di playlist"), "{detail}");
        assert!(detail.contains("subtitle terpisah"), "{detail}");
        // Tanpa pilihan, kalimatnya tetap layak dibaca.
        assert!(!detail.contains("dipilih"), "{detail}");
    }

    #[test]
    fn summary_describes_what_makes_a_stream_undownloadable() {
        let detail = media(MEDIA).describe();
        assert!(detail.contains("3 segmen"), "{detail}");
        assert!(detail.contains("VOD"), "{detail}");
        assert!(detail.contains("fMP4"), "{detail}");
        assert!(detail.contains("1 discontinuity"), "{detail}");
    }

    #[test]
    fn an_unsupported_key_method_names_itself_in_the_refusal() {
        let summary = ManifestSummary {
            kind: Kind::Hls,
            playlist_url: "https://cdn.test/i.m3u8".to_string(),
            segment_count: 10,
            duration_secs: 40.0,
            ended: true,
            encrypted: true,
            unsupported_key: Some("SAMPLE-AES".to_string()),
            external_audio: false,
            container: "ts",
            detail: String::new(),
            quality: None,
        };
        let reason = summary
            .blocker()
            .expect("metode kunci tak didukung ditolak");
        assert!(reason.contains("enkripsi"), "{reason}");
        // Metodenya wajib disebut: "playlist terenkripsi" saja tidak bisa
        // ditindaklanjuti user, dan untuk SAMPLE-AES jawabannya memang
        // "tidak akan pernah bisa", bukan "coba lagi nanti".
        assert!(reason.contains("SAMPLE-AES"), "{reason}");
        assert!(
            reason.contains("AES-128"),
            "alternatifnya disebut: {reason}"
        );
    }

    #[test]
    fn aes128_is_encrypted_but_is_no_longer_a_blocker() {
        // Persis keadaan yang dulu ditolak: `encrypted` true, tapi tidak ada
        // metode yang di luar jangkauan, jadi tidak ada alasan untuk menolak.
        let summary = ManifestSummary {
            kind: Kind::Hls,
            playlist_url: "https://cdn.test/i.m3u8".to_string(),
            segment_count: 10,
            duration_secs: 40.0,
            ended: true,
            encrypted: true,
            unsupported_key: None,
            external_audio: false,
            container: "ts",
            detail: String::new(),
            quality: None,
        };
        assert_eq!(summary.blocker(), None);
    }

    #[test]
    fn dash_is_refused_before_anything_else() {
        // Ketiga penghalang lain diisi sekaligus: yang diuji adalah URUTAN,
        // jadi pesannya harus yang DASH walau kunci dan audio juga bermasalah.
        let summary = ManifestSummary {
            kind: Kind::Dash,
            playlist_url: "https://cdn.test/m.mpd".to_string(),
            segment_count: 0,
            duration_secs: 0.0,
            ended: false,
            encrypted: true,
            unsupported_key: Some("SAMPLE-AES".to_string()),
            external_audio: true,
            container: "ts",
            detail: String::new(),
            quality: None,
        };
        let reason = summary.blocker().expect("DASH ditolak");
        assert!(reason.contains("DASH"), "{reason}");
    }

    #[test]
    fn external_audio_is_refused_because_the_result_would_be_silent() {
        let summary = ManifestSummary {
            kind: Kind::Hls,
            playlist_url: "https://cdn.test/i.m3u8".to_string(),
            segment_count: 10,
            duration_secs: 40.0,
            ended: true,
            encrypted: false,
            unsupported_key: None,
            external_audio: true,
            container: "ts",
            detail: String::new(),
            quality: None,
        };
        let reason = summary.blocker().expect("audio terpisah ditolak");
        assert!(reason.contains("bisu"), "{reason}");
    }

    #[test]
    fn an_empty_playlist_is_refused_instead_of_producing_nothing() {
        let summary = ManifestSummary {
            kind: Kind::Hls,
            playlist_url: "https://cdn.test/i.m3u8".to_string(),
            segment_count: 0,
            duration_secs: 0.0,
            ended: false,
            encrypted: false,
            unsupported_key: None,
            external_audio: false,
            container: "ts",
            detail: String::new(),
            quality: None,
        };
        assert!(summary.blocker().is_some());
    }

    #[test]
    fn a_plain_vod_playlist_has_no_blocker() {
        let summary = ManifestSummary {
            kind: Kind::Hls,
            playlist_url: "https://cdn.test/i.m3u8".to_string(),
            segment_count: 900,
            duration_secs: 1800.0,
            ended: true,
            encrypted: false,
            unsupported_key: None,
            external_audio: false,
            container: "ts",
            detail: String::new(),
            quality: None,
        };
        assert_eq!(summary.blocker(), None);
    }

    #[test]
    fn kind_labels_are_short_and_stable() {
        assert_eq!(Kind::Hls.label(), "HLS");
        assert_eq!(Kind::Dash.label(), "DASH");
    }
}
