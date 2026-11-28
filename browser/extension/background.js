// DLM Download Manager — background service worker (Chrome) / event page (Firefox)
// Mengirim URL download ke aplikasi DLM via native messaging.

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
// Jenis pesan dari content script (content.js).
const VIDEO_MESSAGE = "dlm-video";
const VIDEO_QUERY = "dlm-video-query";

// Buat context menu saat install/update. Tetap buat di startup juga (best-effort)
// karena MV3 service worker bisa restart tanpa onInstalled → menu hilang.
function ensureMenu() {
    chrome.contextMenus.removeAll(() => {
        chrome.contextMenus.create({
            id: MENU_ID,
            title: "Download with DLM",
            contexts: ["link"]
        }, () => { if (chrome.runtime.lastError) {} }); // ignore duplicate id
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

// Tombol overlay dari content script: video yang sumbernya berkas http(s)
// langsung diklik user. Cookie diambil DI SINI (bukan di content script)
// karena hanya background yang punya chrome.cookies — dan justru cookie
// HttpOnly yang dibutuhkan situs ber-login.
chrome.runtime.onMessage.addListener((message, sender, sendResponse) => {
    if (!message || message.type !== VIDEO_MESSAGE || !message.url) {
        return false;
    }
    // `sender.url` diisi browser, bukan halaman, jadi lebih bisa dipercaya
    // daripada referer kiriman content script. Untuk video di dalam iframe
    // nilainya URL iframe itu — dan memang itu Referer yang benar.
    const referer = (sender && sender.url) || message.referer;
    sendToDLM(message.url, referer, message.filename_hint);
    sendResponse({ ok: true });
    // `false` = tidak ada balasan asinkron; sendToDLM berjalan di belakang.
    return false;
});

// Klik ikon toolbar: kirim video dari tab aktif. Jalur cadangan untuk tombol
// overlay yang tertutup elemen halaman, dan untuk halaman yang menolak
// disuntik script.
//
// BATAS: `chrome.tabs.sendMessage` tanpa frameId disiarkan ke semua frame dan
// frame yang menjawab LEBIH DULU yang menang. Untuk video di dalam iframe,
// frame utama bisa menjawab "tidak ada" lebih dulu — pakai tombol overlay di
// dalam player-nya, yang selalu menempel pada frame tempat video berada.
const actionApi = chrome.action || chrome.browser_action;
if (actionApi && actionApi.onClicked) {
    actionApi.onClicked.addListener((tab) => {
        if (!tab || typeof tab.id !== "number") {
            return;
        }
        try {
            chrome.tabs.sendMessage(tab.id, { type: VIDEO_QUERY }, (response) => {
                // lastError wajib dibaca: tab tanpa content script (chrome://,
                // Web Store, PDF viewer) selalu membalas dengan error.
                if (chrome.runtime.lastError || !response || !response.url) {
                    notify(
                        "DLM",
                        "Tidak ada video berkas langsung yang terdeteksi di halaman ini. " +
                            "Stream (HLS/DASH) dan video ber-DRM memang tidak didukung."
                    );
                    return;
                }
                sendToDLM(response.url, response.referer || tab.url, response.filename_hint);
            });
        } catch (error) {
            notify("DLM", "Gagal bertanya ke halaman: " + error);
        }
    });
}

// Opsional: intercept SEMUA download browser dan paksa lewat DLM.
// Hapus komentar blok di bawah untuk mengaktifkan.
// chrome.downloads.onDeterminingFilename.addListener((item) => {
//     if (item.url.startsWith("http")) {
//         chrome.downloads.cancel(item.id);
//         chrome.downloads.erase({ id: item.id });
//         sendToDLM(item.url);
//     }
// });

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

async function sendToDLM(url, referer, filenameHint) {
    const message = { url: url };
    // pageUrl = halaman tempat link diklik. DLM meneruskannya sebagai header
    // Referer, karena banyak situs menolak request tanpa itu (hotlink
    // protection) dengan 403 walau URL-nya sah. Hanya http(s) yang dikirim;
    // pageUrl seperti about:blank atau chrome-extension:// tidak berguna.
    if (referer && /^https?:\/\//i.test(referer)) {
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
    // Cookie sesi login: banyak situs baru mau melayani berkasnya kalau
    // request terautentikasi. DLM menyimpannya HANYA di memori — tidak pernah
    // ditulis ke database — dan nilainya tidak pernah dicetak ke log.
    const cookie = await cookiesFor(url);
    if (cookie) {
        message.cookie = cookie;
    }
    chrome.runtime.sendNativeMessage(NATIVE_HOST, message, (response) => {
        if (chrome.runtime.lastError) {
            // Host tidak terinstall, manifest salah, atau koneksi putus
            console.error("DLM:", chrome.runtime.lastError.message);
            notify("DLM", "Gagal menghubungi DLM: " + chrome.runtime.lastError.message);
            return;
        }
        console.log("DLM:", response);
        if (response && response.status === "ok") {
            notify("Terkirim ke DLM", shorten(url));
        } else {
            const msg = (response && response.msg) || "respons tidak dikenal";
            notify("DLM", "Gagal: " + msg);
        }
    });
}

function notify(title, message) {
    if (!chrome.notifications) return;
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
