// DLM Download Manager — background service worker (Chrome MV3) / event page (Firefox MV2)
//
// Dua pintu masuk ke DLM:
//   1. Takeover    — setiap unduhan browser diambil alih otomatis (one-click, seperti IDM)
//   2. Klik kanan  — "Download with DLM" pada sebuah link
//
// Keduanya berakhir di rantai yang sama:
//   ekstensi → native messaging → dlm-host.py → Unix socket → TUI DLM

const NATIVE_HOST = "com.dlm.downloader";
const MENU_ID = "dlm-download";
// Selaras dengan MAX_COOKIE_LEN di src/download.rs.
const MAX_COOKIE = 32768;

// Batas tunggu balasan DLM. Selama menunggu, unduhan hanya DITAHAN (pause),
// tidak dibatalkan — jadi batas ini cuma menentukan kapan browser mengambil
// alih kembali, bukan nasib berkas user.
const ACK_TIMEOUT_MS = 1500;

// Setelan yang bisa diubah dari popup (klik ikon ekstensi).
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

// Manifest streaming butuh parser segmen (HLS/DASH); DLM mengunduh satu berkas
// per URL, jadi meneruskannya hanya menghasilkan berkas teks .m3u8.
const SKIP_EXTENSIONS = [".m3u8", ".mpd"];

// ── Menu konteks ────────────────────────────────────────────────────────────

// Dibuat saat install/update DAN saat startup: service worker MV3 bisa
// restart tanpa onInstalled, dan menu yang hilang tidak pernah muncul lagi.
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
// Startup best-effort: kalau sudah ada, removeAll + create aman karena error diabaikan
try { ensureMenu(); } catch (_) {}

chrome.contextMenus.onClicked.addListener((info) => {
    if (info.menuItemId === MENU_ID && info.linkUrl) {
        sendFromMenu(info.linkUrl, info.pageUrl);
    }
});

// ── Setelan ────────────────────────────────────────────────────────────────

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

// ── Pembantu ───────────────────────────────────────────────────────────────

function isHttpUrl(url) {
    return typeof url === "string" && /^https?:\/\//i.test(url);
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
// membacanya). Butuh permission "cookies".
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
                if (header.length > MAX_COOKIE) {
                    console.warn("DLM: cookie " + header.length + " byte, terlalu besar — tidak dikirim");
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

// Kirim satu pesan native dan tunggu balasannya.
//
// Resolve `null` kalau host tidak terpasang, DLM tidak menjawab, atau melewati
// ACK_TIMEOUT_MS. Pemanggil memperlakukan `null` sebagai "DLM tidak tersedia"
// — bukan sebagai kegagalan yang perlu dilaporkan ke user.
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

// ── Takeover (one-click) ───────────────────────────────────────────────────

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
    // tidak punya URL yang bisa di-fetch ulang, manifest streaming butuh
    // parser segmen yang belum ada.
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

    const message = { url: item.url };
    // pageUrl/referrer = halaman yang memicu unduhan. DLM meneruskannya sebagai
    // header Referer; tanpa itu situs ber-hotlink-protection menjawab 403.
    if (isHttpUrl(item.referrer)) {
        message.referer = item.referrer;
    }
    const cookie = await cookiesFor(item.url);
    if (cookie) {
        message.cookie = cookie;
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

    // DLM tidak tersedia: kembalikan unduhan ke browser, tanpa notifikasi —
    // user memilih untuk tetap mendapat berkasnya, bukan diberi peringatan.
    if (paused) {
        await resumeDownload(item.id);
    }
}

// ── Klik kanan ─────────────────────────────────────────────────────────────

async function sendFromMenu(url, referer) {
    const message = { url: url };
    // pageUrl = halaman tempat link diklik. Hanya http(s) yang dikirim;
    // nilai seperti about:blank atau chrome-extension:// tidak berguna.
    if (isHttpUrl(referer)) {
        message.referer = referer;
    }
    // Cookie sesi login: banyak situs baru mau melayani berkasnya kalau
    // request terautentikasi. DLM menyimpannya HANYA di memori — tidak pernah
    // ditulis ke database — dan nilainya tidak pernah dicetak ke log.
    const cookie = await cookiesFor(url);
    if (cookie) {
        message.cookie = cookie;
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
    notify("DLM", "Gagal: " + (response.msg || "respons tidak dikenal"));
}

function notify(title, message) {
    if (!chrome.notifications) {
        return;
    }
    chrome.notifications.create({
        type: "basic",
        iconUrl: chrome.runtime.getURL("icons/icon-96.png"),
        title: title,
        message: message
    });
}

function shorten(s) {
    return s.length > 120 ? s.slice(0, 117) + "..." : s;
}
