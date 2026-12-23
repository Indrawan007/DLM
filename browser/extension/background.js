// DLM Download Manager — background service worker (Chrome MV3) / event page (Firefox MV2)
//
// Tiga pintu masuk ke DLM:
//   1. Takeover    — setiap unduhan browser diambil alih otomatis (one-click, seperti IDM)
//   2. Klik kanan  — "Download with DLM" pada sebuah link
//   3. Video/panel — tombol overlay pada <video> (content.js) & panel stream HLS (popup.js)
//
// Semuanya berakhir di rantai yang sama:
//   ekstensi → native messaging → dlm-host.py → Unix socket → TUI DLM

// Muat pengendus stream. Di MV3 (service worker) hanya satu berkas yang boleh
// disebut manifest, jadi berkas tambahan harus lewat importScripts; di MV2
// Firefox keduanya sudah terdaftar di "scripts" dan importScripts tidak ada.
//
// Panggilannya di top level dan hanya dijaga `typeof`: Chrome mensyaratkan
// importScripts dipanggil saat script service worker dimuat, bukan dari dalam
// handler. Alternatifnya (`"type": "module"` + import) tidak tersedia untuk
// event page MV2 Firefox, jadi satu berkas ini yang melayani keduanya.
if (typeof importScripts === "function") {
    try {
        importScripts("sniffer.js");
    } catch (error) {
        console.warn("DLM: sniffer.js gagal dimuat — deteksi stream nonaktif:", error);
    }
}

const NATIVE_HOST = "com.dlm.downloader";
const MENU_ID = "dlm-download";
// Selaras dengan MAX_COOKIE_LEN di src/download.rs. Cookie sesi bisa besar,
// tapi header raksasa hanya membuat server menolak dengan cara membingungkan.
const MAX_COOKIE = 32768;
// Selaras dengan MAX_HINT_LEN di src/download.rs. Batasnya BYTE UTF-8, bukan
// jumlah karakter: judul halaman berbahasa non-ASCII bisa tiga kali lebih
// banyak byte daripada karakternya, dan kalau lebihan itu lolos, DLM membuang
// seluruh hint diam-diam.
const MAX_HINT = 256;
// Batas bitrate tertinggi yang diteruskan ke DLM, dalam bit/detik. Selaras
// MAX_BANDWIDTH_LIMIT di src/server.rs: angka di atas ini hampir pasti salah
// kirim (Mbps tertulis sebagai bps, atau timestamp), dan DLM akan membuangnya
// juga — jadi lebih baik tidak dikirim sama sekali.
const MAX_BANDWIDTH = 2000000000;
// Selaras dengan MAX_USER_AGENT_LEN di src/download.rs.
const MAX_USER_AGENT = 512;
// Jenis pesan dari content script (content.js) dan dari popup.js.
const VIDEO_MESSAGE = "dlm-video";

// Batas tunggu balasan DLM, hanya untuk host yang menggantung: host yang tidak
// terpasang atau DLM yang mati tetap dijawab seketika.
//
// HARUS lebih lama daripada batas host (TAKEOVER_TIMEOUT di dlm-host.py), yang
// lebih lama daripada batas DLM (HANDOFF_TIMEOUT_SECS di src/server.rs). Kalau
// ekstensi menyerah lebih dulu, browser melanjutkan unduhan yang sesaat
// kemudian diterima DLM juga, dan berkasnya terunduh dua kali. Tetap di bawah
// 30 detik, yaitu umur service worker MV3 yang menganggur.
const ACK_TIMEOUT_MS = 25000;

// Setelan takeover yang bisa diubah dari popup (klik ikon ekstensi).
// Sengaja disimpan di chrome.storage.local (terpisah dari dlmVideoSettings di
// storage.sync dan dari daftar stream sesi di storage.session).
const DEFAULTS = { takeover: true };

// Skema yang tidak bisa diunduh DLM: isinya dibuat di memori browser, bukan
// dilayani lewat HTTP. Skema milik ekstensi juga dilewati supaya unduhan
// ekstensi lain tidak ikut terseret.
const SKIP_SCHEMES = [
    "blob:",
    "data:",
    "filesystem:",
    "about:",
    "chrome:",
    "chrome-extension:",
    "moz-extension:",
    "edge:",
    "view-source:"
];

// Manifest streaming tidak diambil alih otomatis lewat `downloads.onCreated`:
// DASH (.mpd) tidak didukung DLM karena perlu muxing, sedangkan HLS (.m3u8)
// punya jalur khusus di panel ekstensi (lengkap dengan pemilih kualitas) atau
// klik kanan "Download with DLM" bila user sengaja ingin mengunduh manifest.
const SKIP_EXTENSIONS = [".m3u8", ".mpd"];

// ── Menu konteks ────────────────────────────────────────────────────────────

// Buat context menu saat install/update. Tetap buat di startup juga (best-effort)
// karena MV3 service worker bisa restart tanpa onInstalled → menu hilang.
function ensureMenu() {
    chrome.contextMenus.removeAll(() => {
        chrome.contextMenus.create({
            id: MENU_ID,
            title: "Download with DLM",
            contexts: ["link"]
        }, () => { if (chrome.runtime.lastError) {} }); // abaikan id duplikat
    });
}
chrome.runtime.onInstalled.addListener(ensureMenu);
// Startup best-effort: jika sudah ada, removeAll+create aman karena ignore error
try { ensureMenu(); } catch (_) {}

chrome.contextMenus.onClicked.addListener((info) => {
    if (info.menuItemId === MENU_ID && info.linkUrl) {
        sendToDLM(info.linkUrl, info.pageUrl);
    }
});

// ── Pesan dari content script (tombol overlay) & popup (panel stream) ───────

// Tombol overlay dari content script: video yang sumbernya berkas http(s)
// langsung diklik user. Cookie diambil DI SINI (bukan di content script)
// karena hanya background yang punya chrome.cookies — dan justru cookie
// HttpOnly yang dibutuhkan situs ber-login.
if (chrome.runtime && chrome.runtime.onMessage) {
    chrome.runtime.onMessage.addListener((message, sender, sendResponse) => {
        if (!message || message.type !== VIDEO_MESSAGE || !message.url) {
            return false;
        }
        // `sender.url` diisi browser, bukan halaman, jadi lebih bisa dipercaya
        // daripada referer kiriman content script. Untuk video di dalam iframe
        // nilainya URL iframe itu — dan memang itu Referer yang benar.
        //
        // Tapi pesan ini juga bisa datang dari panel ekstensi sendiri, dan di sana
        // `sender.url` adalah URL popup (chrome-extension://…). Tanpa penyaring
        // ini, nilai itu akan MENIMPA referer halaman yang benar — lalu dibuang
        // sendToDLM karena bukan http(s), jadi unduhan dikirim tanpa Referer.
        const senderUrl = sender && typeof sender.url === "string" ? sender.url : "";
        const referer = isHttpUrl(senderUrl) ? senderUrl : message.referer;
        sendToDLM(message.url, referer, message.filename_hint, message.max_bandwidth);
        if (typeof sendResponse === "function") {
            sendResponse({ ok: true });
        }
        // `false` = tidak ada balasan asinkron; sendToDLM berjalan di belakang.
        return false;
    });
}

// ── Setelan takeover ────────────────────────────────────────────────────────

function getSettings() {
    return new Promise((resolve) => {
        if (!chrome.storage || !chrome.storage.local) {
            resolve(Object.assign({}, DEFAULTS));
            return;
        }
        try {
            chrome.storage.local.get(DEFAULTS, (value) => {
                resolve(Object.assign({}, DEFAULTS, value || {}));
            });
        } catch (_) {
            resolve(Object.assign({}, DEFAULTS));
        }
    });
}

// ── Pembantu ────────────────────────────────────────────────────────────────

function isHttpUrl(url) {
    return (
        typeof url === "string" &&
        !/[\u0000-\u001f\u007f-\u009f]/.test(url) &&
        /^https?:\/\//i.test(url)
    );
}

function isSkippedScheme(url) {
    const lower = url.toLowerCase();
    return SKIP_SCHEMES.some((scheme) => lower.startsWith(scheme));
}

// Nama berkas diambil dari pathname (bukan URL penuh) supaya query string
// seperti "?format=m3u8" tidak salah dianggap manifest streaming.
function isStreamingManifest(url) {
    let pathname = "";
    try {
        pathname = new URL(url).pathname.toLowerCase();
    } catch (_) {
        return false;
    }
    return SKIP_EXTENSIONS.some((ext) => pathname.endsWith(ext));
}

// Cookie yang akan dikirim browser untuk URL ini — termasuk yang HttpOnly,
// justru itu yang dibutuhkan situs ber-login (document.cookie tidak bisa
// membacanya). Butuh permission "cookies" + host permission di manifest.
//
// Gagal ambil cookie bukan alasan membatalkan unduhan: kembalikan string
// kosong dan biarkan DLM mencoba tanpa autentikasi.
function cookiesFor(url) {
    if (!chrome.cookies || !chrome.cookies.getAll) {
        return Promise.resolve("");
    }
    return new Promise((resolve) => {
        try {
            chrome.cookies.getAll({ url: url }, (cookies) => {
                if (chrome.runtime.lastError || !Array.isArray(cookies)) {
                    resolve("");
                    return;
                }
                const header = cookies.map((c) => c.name + "=" + c.value).join("; ");
                // All-or-nothing: header yang dipotong di tengah nilai bisa
                // membuat server menolak dengan cara yang sulit dijelaskan,
                // jadi kalau kepanjangan lebih baik tidak dikirim sama sekali.
                // Panjangnya boleh disebut di log — isinya tidak.
                if (/[\u0000-\u001f\u007f-\u009f]/.test(header)) {
                    console.warn("DLM: cookie memuat karakter kontrol — tidak dikirim");
                    resolve("");
                    return;
                }
                const cookieBytes = new TextEncoder().encode(header).length;
                if (cookieBytes > MAX_COOKIE) {
                    console.warn("DLM: cookie " + cookieBytes + " byte, terlalu besar — tidak dikirim");
                    resolve("");
                    return;
                }
                resolve(header);
            });
        } catch (_) {
            resolve("");
        }
    });
}

// Nama berkas usulan yang aman dikirim, atau null.
//
// Karakter kontrol DITOLAK, bukan dibersihkan — protokol socket DLM satu baris
// per request, jadi CR/LF di dalam field apa pun memecah satu request menjadi
// dua dan bisa menyelundupkan URL lain ke antrian unduh. Alasannya persis
// seperti cookie ditolak utuh alih-alih dirapikan.
function cleanHint(value) {
    if (typeof value !== "string") {
        return null;
    }
    if (/[\u0000-\u001f\u007f-\u009f]/.test(value)) {
        return null;
    }
    const trimmed = value.trim();
    if (!trimmed) {
        return null;
    }
    return truncateToBytes(trimmed, MAX_HINT);
}

// Batas bitrate (bit/detik) yang layak diteruskan ke DLM, atau null.
//
// Pecahan ditolak walau DLM juga akan menolaknya: lebih baik satu aturan
// di dua tempat daripada nilai yang "hampir" benar sampai ke pemilihan
// kualitas. Boolean ditolak lebih dulu karena di JavaScript `Number(true)`
// adalah 1 — batas 1 bit/detik yang sah bentuknya tapi jelas bukan maksud user.
// User-Agent browser pengirim (opsional, dibuang kalau kosong/cacat/>512 byte).
// DLM hanya meneruskannya ke server bila `forward_browser_user_agent = true`.
function browserUserAgent() {
    if (typeof navigator === "undefined" || !navigator || typeof navigator.userAgent !== "string") {
        return null;
    }
    const value = navigator.userAgent;
    if (/[\u0000-\u001f\u007f-\u009f]/.test(value)) {
        return null;
    }
    const trimmed = value.trim();
    if (!trimmed) {
        return null;
    }
    const bytes = new TextEncoder().encode(trimmed);
    if (bytes.length > MAX_USER_AGENT) {
        return null;
    }
    return trimmed;
}

function cleanBandwidth(value) {
    if (typeof value === "boolean" || value === null || value === "") {
        return null;
    }
    const number = Number(value);
    if (!Number.isFinite(number) || number !== Math.floor(number)) {
        return null;
    }
    if (number <= 0 || number > MAX_BANDWIDTH) {
        return null;
    }
    return number;
}

// Potong ke batas BYTE UTF-8, bukan jumlah karakter.
function truncateToBytes(text, limit) {
    const encoder = new TextEncoder();
    if (encoder.encode(text).length <= limit) {
        return text;
    }
    let end = text.length;
    while (end > 0 && encoder.encode(text.slice(0, end)).length > limit) {
        end -= 1;
    }
    let result = text.slice(0, end);
    // Buang surrogate tinggi yang terpenggal di ujung (emoji, sebagian aksara
    // CJK): pasangan yang terpisah membuat karakternya berubah jadi U+FFFD.
    const last = result.charCodeAt(result.length - 1);
    if (last >= 0xd800 && last <= 0xdbff) {
        result = result.slice(0, -1);
    }
    return result;
}

// Kirim satu pesan native dan tunggu balasannya.
//
// Resolve `null` kalau host tidak terpasang, DLM tidak menjawab, atau melewati
// ACK_TIMEOUT_MS. Pemanggil takeover memperlakukan `null` sebagai "DLM tidak
// tersedia" — bukan sebagai kegagalan yang perlu dilaporkan ke user.
function sendNative(message) {
    return new Promise((resolve) => {
        let settled = false;
        const finish = (value) => {
            if (!settled) {
                settled = true;
                resolve(value);
            }
        };
        const timer = setTimeout(() => finish(null), ACK_TIMEOUT_MS);
        try {
            chrome.runtime.sendNativeMessage(NATIVE_HOST, message, (response) => {
                clearTimeout(timer);
                // `lastError` WAJIB dibaca di dalam callback, kalau tidak
                // Chrome menandainya sebagai unchecked runtime error.
                finish(chrome.runtime.lastError ? null : response);
            });
        } catch (_) {
            clearTimeout(timer);
            finish(null);
        }
    });
}

function pauseDownload(id) {
    return new Promise((resolve) => {
        try {
            chrome.downloads.pause(id, () => resolve(!chrome.runtime.lastError));
        } catch (_) {
            resolve(false);
        }
    });
}

function resumeDownload(id) {
    return new Promise((resolve) => {
        try {
            chrome.downloads.resume(id, () => resolve(!chrome.runtime.lastError));
        } catch (_) {
            resolve(false);
        }
    });
}

function cancelDownload(id) {
    return new Promise((resolve) => {
        try {
            chrome.downloads.cancel(id, () => resolve(!chrome.runtime.lastError));
        } catch (_) {
            resolve(false);
        }
    });
}

function eraseDownload(id) {
    try {
        chrome.downloads.erase({ id: id }, () => { if (chrome.runtime.lastError) {} });
    } catch (_) {}
}

function searchDownload(id) {
    return new Promise((resolve) => {
        try {
            chrome.downloads.search({ id: id }, (items) => {
                if (chrome.runtime.lastError || !Array.isArray(items)) {
                    resolve(null);
                    return;
                }
                resolve(items.length > 0 ? items[0] : null);
            });
        } catch (_) {
            resolve(null);
        }
    });
}

// ── Takeover (one-click) ────────────────────────────────────────────────────

// Id unduhan yang sudah pernah ditangani. `onCreated` bisa terpanggil lagi
// untuk id yang sama, dan mengirim dua kali berarti dua task di DLM.
//
// Dibatasi jumlahnya: service worker MV3 hidup lama, dan Set tanpa batas akan
// tumbuh sepanjang sesi browser.
const handled = new Set();
const MAX_HANDLED = 256;

// Catat id SEBELUM ada `await` sama sekali — kalau tidak, dua pemanggilan
// beruntun untuk unduhan yang sama bisa sama-sama lolos pemeriksaan dan
// mengirim dua URL ke DLM.
function markHandled(id) {
    handled.add(id);
    if (handled.size > MAX_HANDLED) {
        const oldest = handled.values().next().value;
        handled.delete(oldest);
    }
}

if (chrome.downloads && chrome.downloads.onCreated) {
    chrome.downloads.onCreated.addListener((item) => {
        interceptDownload(item).catch((e) => console.error("DLM:", e));
    });
}

async function interceptDownload(item) {
    if (!item || typeof item.id !== "number") {
        return;
    }
    if (handled.has(item.id)) {
        return;
    }
    // Unduhan yang dibuat ekstensi ini sendiri (mis. fallback) tidak boleh
    // dicegat lagi — itu loop tanpa akhir.
    if (item.byExtensionId) {
        return;
    }
    // Hanya http(s) yang bisa diunduh DLM, dan hanya berkas biasa: blob:/data:
    // tidak punya URL yang bisa di-fetch ulang; manifest streaming (.m3u8/.mpd)
    // ditangani lewat panel stream atau klik kanan.
    if (!isHttpUrl(item.url) || isSkippedScheme(item.url) || isStreamingManifest(item.url)) {
        return;
    }
    markHandled(item.id);

    const settings = await getSettings();
    if (!settings.takeover) {
        return;
    }

    // Berkas super kecil bisa selesai sebelum sempat ditahan. Kalau sudah
    // bukan in_progress, biarkan browser yang menyelesaikannya — jangan
    // dikirim dobel ke DLM.
    const before = await searchDownload(item.id);
    const state = before ? before.state : "unknown";
    if (state !== "in_progress") {
        return;
    }

    // Tahan dulu, JANGAN batalkan. Kalau DLM ternyata mati, unduhan ini cukup
    // di-resume dan browser melanjutkannya — tidak ada byte yang hilang dan
    // tidak ada yang perlu diulang manual.
    const paused = await pauseDownload(item.id);
    if (!paused) {
        // Tidak bisa menahan dengan aman (API tidak tersedia, atau unduhan
        // sudah berpindah state). Membatalkannya berarti berkas user hilang,
        // jadi browser dibiarkan menyelesaikannya.
        return;
    }

    // `takeover`: DLM baru menjawab `ok` sesudah servernya benar-benar mau
    // melayani URL ini. Tautan sekali pakai atau sesi yang ditolak dijawab
    // `error`, dan browser melanjutkan unduhannya sendiri.
    const message = { url: item.url, takeover: true };
    // referrer = halaman yang memicu unduhan. DLM meneruskannya sebagai
    // header Referer; tanpa itu situs ber-hotlink-protection menjawab 403.
    if (isHttpUrl(item.referrer)) {
        message.referer = item.referrer;
    }
    const cookie = await cookiesFor(item.url);
    if (cookie) {
        message.cookie = cookie;
    }
    const userAgent = browserUserAgent();
    if (userAgent) {
        message.user_agent = userAgent;
    }

    const response = await sendNative(message);
    if (response && response.status === "ok") {
        // Hapus entri browser HANYA kalau pembatalannya benar-benar berhasil.
        // Kalau `cancel` gagal, entri yang masih "paused" itu satu-satunya
        // jejak unduhan ini di browser — membiarkannya membuat user masih
        // bisa melihat/membatalkannya sendiri, alih-alih menghilang diam-diam.
        if (await cancelDownload(item.id)) {
            eraseDownload(item.id);
        }
        return;
    }

    // DLM mati atau tidak bisa mengunduhnya: kembalikan ke browser, tanpa notifikasi —
    // user memilih untuk tetap mendapat berkasnya, bukan diberi peringatan.
    if (paused) {
        await resumeDownload(item.id);
    }
}

// ── Kirim manual (klik kanan, tombol overlay video, panel stream) ───────────

async function sendToDLM(url, referer, filenameHint, maxBandwidth) {
    if (!isHttpUrl(url)) {
        notify("DLM", "URL tidak didukung atau tidak valid");
        return;
    }
    const message = { url: url };
    // pageUrl = halaman tempat link diklik. DLM meneruskannya sebagai header
    // Referer, karena banyak situs menolak request tanpa itu (hotlink
    // protection) dengan 403 walau URL-nya sah. Hanya http(s) yang dikirim;
    // pageUrl seperti about:blank atau chrome-extension:// tidak berguna.
    if (isHttpUrl(referer)) {
        message.referer = referer;
    }
    // Judul halaman tempat video diputar, sebagai usulan nama berkas. URL
    // video dari CDN sering hanya berisi token (".../a1b2c3d4?token=..."), dan
    // nama turunan URL itu tidak berarti apa pun bagi user. DLM memakainya
    // HANYA kalau server tidak menyebut nama sendiri lewat Content-Disposition,
    // jadi usulan ini tidak pernah mengalahkan server.
    const hint = cleanHint(filenameHint);
    if (hint) {
        message.filename_hint = hint;
    }
    // Batas bitrate pilihan user dari panel. Hanya dikirim kalau berupa
    // bilangan bulat positif yang masuk akal: tanpa key ini DLM mengambil
    // kualitas terbaik, sedangkan key bernilai 0 akan membuatnya mengambil
    // kualitas TERENDAH — dua hal yang sangat berbeda bagi user.
    const ceiling = cleanBandwidth(maxBandwidth);
    if (ceiling) {
        message.max_bandwidth = ceiling;
    }
    // Cookie sesi login: banyak situs baru mau melayani berkasnya kalau
    // request terautentikasi. DLM menyimpannya HANYA di memori — tidak pernah
    // ditulis ke database — dan nilainya tidak pernah dicetak ke log.
    const cookie = await cookiesFor(url);
    if (cookie) {
        message.cookie = cookie;
    }
    const userAgent = browserUserAgent();
    if (userAgent) {
        message.user_agent = userAgent;
    }

    const response = await sendNative(message);
    if (response && response.status === "ok") {
        notify("Terkirim ke DLM", shorten(url));
        return;
    }
    if (!response) {
        notify("DLM", "Gagal menghubungi DLM: host tidak merespons");
        return;
    }
    const msg = response.msg || "respons tidak dikenal";
    notify("DLM", "Gagal: " + msg);
}

function notify(title, message) {
    if (!chrome.notifications) return;
    chrome.notifications.create({
        type: "basic",
        iconUrl: chrome.runtime.getURL("icons/icon-96.png"),
        title: title,
        message: message
    }, () => {
        // Baca lastError supaya tidak muncul unchecked runtime error bila ikon/daemon gagal.
        void chrome.runtime.lastError;
    });
}

function shorten(s) {
    return s.length > 120 ? s.slice(0, 117) + "..." : s;
}
