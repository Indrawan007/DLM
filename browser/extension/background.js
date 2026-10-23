// DLM Download Manager — background service worker (Chrome) / event page (Firefox)
// Mengirim URL download ke aplikasi DLM via native messaging.

const NATIVE_HOST = "com.dlm.downloader";
const MENU_ID = "dlm-download";
// Selaras dengan MAX_COOKIE_LEN di src/download.rs. Cookie sesi bisa besar,
// tapi header raksasa hanya membuat server menolak dengan cara membingungkan.
const MAX_COOKIE = 32768;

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

async function sendToDLM(url, referer) {
    const message = { url: url };
    // pageUrl = halaman tempat link diklik. DLM meneruskannya sebagai header
    // Referer, karena banyak situs menolak request tanpa itu (hotlink
    // protection) dengan 403 walau URL-nya sah. Hanya http(s) yang dikirim;
    // pageUrl seperti about:blank atau chrome-extension:// tidak berguna.
    if (referer && /^https?:\/\//i.test(referer)) {
        message.referer = referer;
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
