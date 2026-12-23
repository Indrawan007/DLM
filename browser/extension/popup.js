// DLM Download Manager — panel ekstensi (popup)
//
// Menampilkan status DLM, sakelar ambil-alih unduhan browser (one-click),
// serta apa yang terdeteksi di tab aktif:
//
//   - Ambil alih unduhan    → sakelar `takeover` di `chrome.storage.local` +
//                             ping live ke aplikasi DLM desktop.
//   - Video berkas langsung → berkas http(s) dari DOM halaman, bisa langsung
//                             dikirim ke DLM.
//   - Media di jaringan     → manifest HLS (bisa dikirim + pemilih kualitas,
//                             termasuk AES-128), berkas media, serta laporan
//                             manifest DASH / SAMPLE-AES yang ditolak DLM.
//
// Keamanan render: URL, judul, dan Content-Type yang ditampilkan di sini
// berasal dari lalu lintas jaringan, yaitu masukan yang tidak tepercaya.
// Semuanya masuk lewat `textContent` / `createElement`, tidak pernah
// `innerHTML` — menyisipkannya sebagai HTML akan memberi halaman jalan
// menyuntik markup ke dokumen ekstensi.

"use strict";

// Jenis pesan. String yang sama ditulis di sniffer.js, content.js, dan
// background.js; panel sengaja tidak memuat berkas-berkas itu, karena memuat
// sniffer.js di sini akan mendaftarkan listener webRequest kedua di konteks panel.
const NATIVE_HOST = "com.dlm.downloader";
const PING_TIMEOUT_MS = 1200;
const TAKEOVER_DEFAULTS = { takeover: true };
const QUERY_STREAMS = "dlm-streams-query";
const RELOAD_STREAMS = "dlm-streams-reload";
const VIDEO_MESSAGE = "dlm-video";
const VIDEO_QUERY = "dlm-video-query";
const SETTINGS_KEY = "dlmVideoSettings";

const DEFAULT_SETTINGS = {
    enabled: true,
    minWidthPx: 200,
    minDurationSecs: 10,
    disabledSites: []
};

// Nilai bawaan yang sama dengan `DEFAULTS` di content.js dan dijepit dengan
// aturan yang sama. Dibuat lewat fungsi, bukan objek bersama: `disabledSites`
// adalah array, dan salinan dangkal akan membuat state panel berbagi array
// dengan konstanta ini.
function defaultSettings() {
    return {
        enabled: DEFAULT_SETTINGS.enabled,
        minWidthPx: DEFAULT_SETTINGS.minWidthPx,
        minDurationSecs: DEFAULT_SETTINGS.minDurationSecs,
        disabledSites: DEFAULT_SETTINGS.disabledSites.slice()
    };
}

const state = {
    tab: null,
    host: "",
    direct: null,
    directError: "",
    streams: null,
    segments: 0,
    hasSessionStorage: true,
    detecting: true,
    settings: defaultSettings()
};

document.addEventListener("DOMContentLoaded", init);

function init() {
    initTakeover();
    checkDlmStatus();
    try {
        chrome.tabs.query({ active: true, currentWindow: true }, (found) => {
            if (chrome.runtime.lastError || !found || !found.length) {
                renderAll();
                return;
            }
            state.tab = found[0];
            state.host = hostOf(state.tab.url);
            const hostNode = document.getElementById("host");
            if (hostNode) {
                hostNode.textContent = state.host || "tab ini";
                hostNode.title = state.tab.url || "";
            }
            loadDirectVideo();
            loadStreams();
            loadSettings();
        });
    } catch (error) {
        renderAll();
    }
    renderAll();
}

// ── takeover & status DLM desktop ──────────────────────────────────────────

function initTakeover() {
    const toggle = document.getElementById("takeover");
    if (!toggle) {
        return;
    }
    if (chrome.storage && chrome.storage.local) {
        try {
            chrome.storage.local.get(TAKEOVER_DEFAULTS, (value) => {
                if (chrome.runtime && chrome.runtime.lastError) {
                    toggle.checked = TAKEOVER_DEFAULTS.takeover;
                    return;
                }
                const merged = Object.assign({}, TAKEOVER_DEFAULTS, value || {});
                toggle.checked = !!merged.takeover;
            });
        } catch (error) {
            toggle.checked = TAKEOVER_DEFAULTS.takeover;
        }
    }
    toggle.addEventListener("change", () => {
        if (!chrome.storage || !chrome.storage.local) {
            return;
        }
        try {
            chrome.storage.local.set({ takeover: toggle.checked }, () => {
                if (chrome.runtime && chrome.runtime.lastError) {
                    setStatus("Gagal menyimpan setelan takeover.", true);
                }
            });
        } catch (error) {
            setStatus("Gagal menyimpan setelan takeover.", true);
        }
    });
}

// Balasan DLM untuk ping: native host memeriksa socket DLM dan meneruskan
// {"status":"ok"} tanpa menambah task. Timeout pendek supaya panel tidak
// menggantung saat DLM tidak berjalan.
function pingDlm() {
    return new Promise((resolve) => {
        if (!chrome.runtime || !chrome.runtime.sendNativeMessage) {
            resolve(null);
            return;
        }
        let settled = false;
        const finish = (value) => {
            if (!settled) {
                settled = true;
                resolve(value);
            }
        };
        const timer = setTimeout(() => finish(null), PING_TIMEOUT_MS);
        try {
            chrome.runtime.sendNativeMessage(NATIVE_HOST, { ping: true }, (response) => {
                clearTimeout(timer);
                // `lastError` wajib dibaca di dalam callback.
                finish(chrome.runtime.lastError ? null : response);
            });
        } catch (error) {
            clearTimeout(timer);
            finish(null);
        }
    });
}

function checkDlmStatus() {
    const badge = document.getElementById("dlm-status");
    if (!badge) {
        return;
    }
    pingDlm().then((response) => {
        if (response && response.status === "ok") {
            badge.textContent = "DLM aktif";
            badge.className = "dlm-status ok";
            badge.title = "Aplikasi DLM berjalan dan siap menerima unduhan.";
        } else {
            badge.textContent = "DLM mati";
            badge.className = "dlm-status bad";
            badge.title = "DLM tidak terdeteksi — jalankan `dlm` di terminal. Unduhan tetap dilanjutkan browser.";
        }
    });
}

function hostOf(url) {
    try {
        return new URL(url).hostname.toLowerCase();
    } catch (error) {
        return "";
    }
}

function isSiteBlocked(host, disabledSites) {
    if (!host || !Array.isArray(disabledSites)) {
        return false;
    }
    return disabledSites.some(
        (site) => site !== "" && (host === site || host.endsWith("." + site))
    );
}

// ── ambil data ─────────────────────────────────────────────────────────────

function loadDirectVideo() {
    if (!state.tab || typeof state.tab.id !== "number") {
        state.directError = "Tab tidak dikenal.";
        renderDirect();
        return;
    }
    try {
        chrome.tabs.sendMessage(state.tab.id, { type: VIDEO_QUERY }, (response) => {
            if (chrome.runtime.lastError) {
                // Halaman yang tidak bisa disuntik content script: chrome://,
                // Chrome Web Store, penampil PDF, tab kosong.
                state.directError = "Halaman ini tidak bisa diperiksa (halaman browser atau tanpa konten web).";
            } else if (!response || !response.url) {
                state.directError = "Tidak ada video berkas langsung. Sumbernya mungkin stream (lihat di bawah).";
            } else {
                state.direct = response;
            }
            renderDirect();
        });
    } catch (error) {
        state.directError = "Gagal bertanya ke halaman: " + messageOf(error);
        renderDirect();
    }
}

function loadStreams() {
    try {
        chrome.runtime.sendMessage(
            { type: QUERY_STREAMS, tabId: state.tab ? state.tab.id : null },
            (response) => {
                if (chrome.runtime.lastError || !response) {
                    state.streams = [];
                    state.segments = 0;
                } else {
                    state.streams = Array.isArray(response.streams) ? response.streams : [];
                    state.segments = Number(response.segments) || 0;
                    state.hasSessionStorage = response.sessionStorage !== false;
                    state.detecting = response.detecting !== false;
                }
                renderStreams();
                renderSettings();
            }
        );
    } catch (error) {
        state.streams = [];
        renderStreams();
    }
}

function loadSettings() {
    if (!chrome.storage || !chrome.storage.sync) {
        renderSettings();
        return;
    }
    try {
        chrome.storage.sync.get(SETTINGS_KEY, (stored) => {
            if (!chrome.runtime.lastError && stored && stored[SETTINGS_KEY]) {
                state.settings = normalizeSettings(stored[SETTINGS_KEY]);
            }
            renderSettings();
        });
    } catch (error) {
        renderSettings();
    }
}

// Nilai storage tetap diperlakukan sebagai masukan: dijepit ke rentang wajar,
// mengikuti pola Config::sanitize di src/config.rs.
//
// Panel hanya mengubah `disabledSites`, tapi seluruh objek ditulis balik apa
// adanya — `minDurationSecs` dan `minWidthPx` dipakai content.js dan tidak
// boleh hilang hanya karena panel tidak menampilkannya.
function normalizeSettings(value) {
    const source = value && typeof value === "object" ? value : {};
    const duration = Number(source.minDurationSecs);
    const width = Number(source.minWidthPx);
    const sites = Array.isArray(source.disabledSites) ? source.disabledSites : [];
    return {
        enabled: source.enabled !== false,
        minDurationSecs:
            Number.isFinite(duration) && duration >= 0
                ? Math.min(duration, 3600)
                : DEFAULT_SETTINGS.minDurationSecs,
        minWidthPx:
            Number.isFinite(width) && width > 0 ? Math.min(width, 4096) : DEFAULT_SETTINGS.minWidthPx,
        disabledSites: sites
            .filter((site) => typeof site === "string")
            .map((site) => site.trim().toLowerCase().replace(/^\.+/, "").replace(/\/.*$/, ""))
            .filter((site) => site !== "")
            .slice(0, 200)
    };
}

// ── render ─────────────────────────────────────────────────────────────────

function make(tag, text, className) {
    const node = document.createElement(tag);
    if (text !== null && text !== undefined) {
        node.textContent = String(text);
    }
    if (className) {
        node.className = className;
    }
    return node;
}

function clear(node) {
    while (node.firstChild) {
        node.removeChild(node.firstChild);
    }
    return node;
}

function renderAll() {
    renderDirect();
    renderStreams();
    renderSettings();
}

function renderDirect() {
    const box = clear(document.getElementById("direct"));
    if (state.direct && state.direct.url) {
        const row = make("div", null, "row");
        const name = make("span", state.direct.filename_hint || state.direct.url, "name");
        name.title = state.direct.url;
        row.appendChild(name);
        const button = make("button", "Kirim ke DLM", "primary");
        button.addEventListener("click", () => sendDirect());
        row.appendChild(button);
        box.appendChild(row);
        box.appendChild(make("div", state.direct.url, "url"));
        return;
    }
    box.appendChild(make("p", state.directError || "Memeriksa halaman…", "empty"));
}

// Batas berkas media yang masih dianggap "video utuh". DASH mengirim tiap
// segmen sebagai `video/mp4` dan URL-nya sering tanpa ekstensi, jadi segmen
// seperti itu sampai di sini sebagai berkas biasa — dan menawarkan tombol
// kirim untuk tiap potongannya berarti user mengunduh beberapa detik video
// lalu mengira fiturnya rusak. Melebihi batas ini, tombolnya disembunyikan dan
// alasannya dijelaskan.
//
// Angka 4 dipilih karena satu halaman wajar memuat sedikit berkas utuh (video
// utama + satu audio + mungkin cuplikan), sedangkan segmen selalu datang
// puluhan.
const MAX_SENDABLE_FILES = 4;

function renderStreams() {
    const box = clear(document.getElementById("streams"));
    const note = document.getElementById("stream-note");
    const streams = Array.isArray(state.streams) ? state.streams : [];

    // Daftar kosong punya empat sebab yang berbeda, dan hanya satu di
    // antaranya berarti "halaman ini memang tidak memutar apa pun". Semua
    // dijelaskan, supaya user tidak menyimpulkan bahwa fiturnya rusak.
    const notes = [];
    const blocked = isSiteBlocked(state.host, state.settings.disabledSites);
    if (!state.settings.enabled) {
        notes.push("Deteksi video dimatikan seluruhnya (enabled: false di preferensi).");
    } else if (blocked) {
        notes.push(
            "Deteksi dimatikan untuk " + state.host + " — nyalakan lagi lewat sakelar di bawah."
        );
    }
    if (!state.detecting) {
        notes.push(
            "Deteksi stream tidak aktif: webRequest tidak tersedia di ekstensi ini, " +
                "jadi lalu lintas jaringan tidak terlihat sama sekali."
        );
    }
    if (countKind(streams, "hls") > 0) {
        notes.push(
            "Stream HLS dikirim sebagai manifest-nya: DLM mengunduh segmen satu per " +
                "satu sendiri (tanpa ffmpeg), memilih kualitas dari master playlist — " +
                "yang terbaik, atau yang terbaik di bawah batas yang Anda pilih di " +
                "kartu stream — dan menyimpan hasilnya sebagai .ts atau .mp4. Stream " +
                "AES-128 ikut terunduh: DLM mengambil kuncinya dari URI yang tertulis " +
                "di playlist lalu membuka segmennya sendiri. Metode lain (SAMPLE-AES) " +
                "ditolak dengan alasannya, jadi tombolnya disembunyikan di sini."
        );
    }
    if (countKind(streams, "dash") > 0) {
        notes.push(
            "Stream DASH di bawah baru TERDETEKSI: video dan audionya berada di track " +
                "terpisah dan wajib di-mux, yang belum didukung DLM. Yang bisa " +
                "dilakukan sekarang menyalin URL manifest-nya."
        );
    }
    const files = countKind(streams, "file") + countKind(streams, "audio");
    if (files > MAX_SENDABLE_FILES) {
        notes.push(
            files +
                " berkas media terlihat di tab ini — hampir pasti potongan stream, " +
                "bukan video utuh, jadi tombol kirim disembunyikan. Mengirim satu " +
                "potongan hanya mengunduh beberapa detik video."
        );
    }
    if (!state.hasSessionStorage && streams.length > 0) {
        notes.push(
            "Browser ini tidak menyediakan storage.session, jadi daftar ini hilang " +
                "kalau halaman background dimuat ulang."
        );
    }

    note.hidden = notes.length === 0;
    clear(note);
    for (const text of notes) {
        note.appendChild(make("p", text));
    }

    if (!streams.length) {
        box.appendChild(make("p", "Belum ada media yang terlihat di tab ini.", "empty"));
        return;
    }

    for (const stream of streams) {
        box.appendChild(renderStream(stream, streams));
    }
    if (state.segments > 0) {
        box.appendChild(
            make(
                "p",
                state.segments + " respons segmen tercatat (URL segmen tidak disimpan).",
                "muted"
            )
        );
    }
}

function countKind(streams, kind) {
    if (!Array.isArray(streams)) {
        return 0;
    }
    return streams.filter((stream) => stream && stream.kind === kind).length;
}

// Boleh dikirim ke DLM kalau:
//   - berkas media biasa (jalur Fase 1: URL http(s) yang diunduh apa adanya) dan
//     jumlahnya masih masuk akal untuk satu halaman, ATAU
//   - manifest HLS yang kuncinya bisa dibuka DLM sendiri (jalur Fase 3: DLM
//     mengunduh segmen sendiri dan memilih kualitas dari master playlist).
//
// DASH dan HLS dengan metode kunci yang tidak bisa dibuka DLM tidak pernah
// ditawar: DLM menolaknya dengan alasan yang jelas, dan tombol yang hanya
// menghasilkan baris error di DLM tidak membantu siapa pun. Alasannya tetap
// ditampilkan sebagai peringatan di kartu.
function canSend(stream, streams) {
    if (!stream) {
        return false;
    }
    if (stream.kind === "hls") {
        return isDownloadableHls(stream);
    }
    if (stream.kind !== "file" && stream.kind !== "audio") {
        return false;
    }
    if (!Array.isArray(streams)) {
        return true;
    }
    return countKind(streams, "file") + countKind(streams, "audio") <= MAX_SENDABLE_FILES;
}

// HLS yang bisa diunduh downloader segmen native DLM.
//
// Manifest yang gagal dibaca TETAP boleh dikirim: ekstensi membaca tanpa Referer
// halaman dan tanpa cookie yang sama, sedangkan DLM mem-probe sendiri dengan
// keduanya dan melaporkan hasilnya apa adanya. Menahan tombol di sini akan
// menyembunyikan stream yang sebenarnya bisa diunduh.
function isDownloadableHls(stream) {
    const manifest = stream && stream.manifest;
    if (!manifest || manifest.error) {
        return true;
    }
    return unsupportedKeyMethods(manifest).length === 0;
}

// Metode enkripsi yang benar-benar aktif (`METHOD=NONE` bukan enkripsi).
function activeKeyMethods(manifest) {
    const methods = manifest && Array.isArray(manifest.keyMethods) ? manifest.keyMethods : [];
    return methods.filter((method) => method !== "NONE");
}

// Metode aktif yang TIDAK bisa dibuka DLM sendiri.
//
// Cermin `KeyMethod::is_supported` di src/stream.rs — keduanya harus setuju,
// karena tombol di panel ini menjanjikan apa yang akan dilakukan DLM.
//
// AES-128 bisa dibuka: kuncinya diunduh dari URI yang tertulis di playlist dan
// SELURUH segmen adalah ciphertext AES-128-CBC penuh dengan padding PKCS#7,
// jadi membukanya tidak perlu tahu apa pun tentang isi segmennya. SAMPLE-AES
// tidak: yang terenkripsi di sana hanya sebagian NAL unit, sisanya dibiarkan
// terbuka, jadi membukanya butuh parser TS/MP4 dan hasilnya tetap tidak bisa
// diputar pemutar biasa tanpa dekripsi CENC.
function unsupportedKeyMethods(manifest) {
    return activeKeyMethods(manifest).filter((method) => method !== "AES-128");
}

function renderStream(stream, streams) {
    const card = make("div", null, "stream");
    const sendable = canSend(stream, streams);
    // Pemilihnya dibuat lebih dulu dari tombolnya: klik tombol harus membaca
    // nilai yang sedang terpilih, dan satu-satunya cara jujur melakukannya
    // adalah memegang elemen itu sendiri — bukan menyalin nilainya ke state,
    // karena panel dirender ulang kapan saja oleh flush sniffer dan salinan
    // itu akan kembali ke "otomatis" tanpa user tahu.
    const picker = sendable ? renderQualityPicker(stream) : null;

    const head = make("div", null, "row");
    head.appendChild(make("span", kindLabel(stream.kind), "badge " + kindClass(stream.kind)));
    head.appendChild(make("span", streamLabel(stream), "name"));
    if (sendable) {
        const send = make("button", "Kirim ke DLM", "primary");
        // Dibaca saat klik, bukan saat render.
        const chosen = () => (picker ? picker.select.value : "");
        send.addEventListener("click", () => sendStream(stream, chosen()));
        head.appendChild(send);
    }
    const copy = make("button", "Salin URL");
    copy.addEventListener("click", () => copyText(stream.url, "URL disalin"));
    head.appendChild(copy);
    card.appendChild(head);

    card.appendChild(make("div", stream.url, "url"));

    const detail = manifestSummary(stream);
    if (detail.length) {
        const table = make("table");
        for (const row of detail) {
            const tr = make("tr");
            tr.appendChild(make("th", row[0]));
            tr.appendChild(make("td", row[1]));
            table.appendChild(tr);
        }
        card.appendChild(table);
    }

    if (picker) {
        card.appendChild(picker.row);
    }

    const warning = manifestWarning(stream);
    if (warning) {
        const box = make("div", null, "row");
        box.appendChild(make("span", warning, "badge warn"));
        card.appendChild(box);
    }
    return card;
}

// Satu baris `<select>` untuk membatasi kualitas, atau null kalau stream ini
// tidak punya tangga kualitas untuk dipilih (berkas biasa, media playlist
// langsung, atau master yang variant-nya tidak menyebut bitrate).
//
// Pilihan default adalah "otomatis", dan itu bukan sekadar label: nilainya
// string kosong, jadi tidak ada `max_bandwidth` yang dikirim dan DLM memilih
// kualitas terbaik seperti sebelumnya.
function renderQualityPicker(stream) {
    const options = qualityOptions(stream);
    if (!options.length) {
        return null;
    }
    const row = make("div", null, "row quality");
    const select = make("select");
    const auto = make("option", "Otomatis — kualitas terbaik");
    auto.value = "";
    select.appendChild(auto);
    for (const option of options) {
        const node = make("option", option.label);
        node.value = String(option.value);
        select.appendChild(node);
    }
    const label = make("label", "Maksimum ");
    label.appendChild(select);
    row.appendChild(label);
    row.appendChild(
        make("span", "DLM mengambil kualitas terbaik yang tidak melewati batas ini.", "muted")
    );
    return { row: row, select: select };
}

function kindLabel(kind) {
    if (kind === "hls") return "HLS";
    if (kind === "dash") return "DASH";
    if (kind === "file") return "berkas";
    if (kind === "audio") return "audio";
    return String(kind || "?");
}

function kindClass(kind) {
    if (kind === "dash") return "dash";
    if (kind === "file" || kind === "audio") return "file";
    return "";
}

function streamLabel(stream) {
    // Berkas media biasa tidak punya manifest untuk dibaca; yang berguna di
    // sini adalah jenisnya dan berapa kali ia diminta — satu video progresif
    // yang di-seek menghasilkan banyak request ke URL yang sama.
    if (stream.kind === "file" || stream.kind === "audio") {
        const hits = Number(stream.hits) || 0;
        return (stream.contentType || "media") + (hits > 1 ? " · " + hits + " request" : "");
    }
    const manifest = stream.manifest;
    if (!manifest) {
        return "manifest belum dibaca";
    }
    if (manifest.error) {
        return "gagal dibaca";
    }
    if (stream.kind === "hls" && manifest.isMaster) {
        return manifest.variants.length + " kualitas tersedia";
    }
    if (stream.kind === "hls") {
        return manifest.ended ? "VOD" : "live";
    }
    return manifest.type === "dynamic" ? "live" : "VOD";
}

function manifestSummary(stream) {
    const manifest = stream.manifest;
    if (!manifest) {
        return [];
    }
    if (manifest.error) {
        return [["kesalahan", manifest.error]];
    }
    const rows = [];
    if (stream.kind === "dash") {
        rows.push(["representation", String(manifest.representations)]);
        rows.push(["durasi", formatDuration(manifest.durationSecs) || "tidak disebut"]);
        rows.push([
            "segment",
            manifest.segmentTemplate ? "SegmentTemplate" : manifest.segmentList ? "SegmentList" : "lainnya"
        ]);
        rows.push(["ContentProtection", String(manifest.contentProtections)]);
        return rows;
    }
    if (manifest.isMaster) {
        rows.push(["kualitas", variantList(manifest.variants)]);
        return rows;
    }
    rows.push(["segmen", String(manifest.segmentCount)]);
    rows.push(["durasi", formatDuration(manifest.totalDuration) || "tidak disebut"]);
    rows.push(["tipe", manifest.ended ? "VOD (#EXT-X-ENDLIST)" : "live / belum berakhir"]);
    if (manifest.playlistType) {
        rows.push(["EXT-X-PLAYLIST-TYPE", manifest.playlistType]);
    }
    if (manifest.keyMethods.length) {
        rows.push(["enkripsi", manifest.keyMethods.join(", ")]);
    }
    if (manifest.hasInitSegment) {
        rows.push(["format", "fMP4 (ada #EXT-X-MAP)"]);
    }
    if (manifest.hasByteRange) {
        rows.push(["EXT-X-BYTERANGE", "ya"]);
    }
    if (manifest.discontinuities > 0) {
        rows.push(["discontinuity", String(manifest.discontinuities)]);
    }
    return rows;
}

function variantList(variants) {
    if (!Array.isArray(variants) || !variants.length) {
        return "tidak ada";
    }
    const byAverage = usesAverage(variants);
    return variants
        .slice(0, 6)
        .map((variant) => qualityLabel(variant, byAverage))
        .join(", ");
}

function manifestWarning(stream) {
    const manifest = stream.manifest;
    if (!manifest || manifest.error) {
        return "";
    }
    if (stream.kind === "dash" && manifest.contentProtections > 0) {
        return "Ada ContentProtection — kemungkinan ber-DRM dan tidak bisa diunduh.";
    }
    const ditolak = unsupportedKeyMethods(manifest);
    if (ditolak.length) {
        return "Enkripsi " + ditolak.join("/") + " — DLM hanya bisa membuka " +
            "AES-128 sendiri, jadi tombol kirim disembunyikan.";
    }
    const live = stream.kind === "hls" && !manifest.ended && !manifest.isMaster;
    if (live) {
        // "Live" didahulukan dari catatan enkripsi: yang satu menentukan APA
        // yang didapat user (snapshot, bukan seluruh siaran), yang lain hanya
        // menjelaskan caranya. Keduanya dikatakan kalau keduanya berlaku.
        const snapshot = "Stream live: tidak ada #EXT-X-ENDLIST, jadi yang diunduh " +
            "DLM adalah snapshot segmen yang terdaftar saat ini.";
        if (activeKeyMethods(manifest).length) {
            return snapshot + " Segmennya AES-128: kuncinya diambil dari URI di playlist.";
        }
        return snapshot;
    }
    if (activeKeyMethods(manifest).length) {
        // Bukan peringatan penolakan, tapi tetap dikatakan: user perlu tahu
        // berkasnya terenkripsi dan kuncinya akan diminta dari URI di playlist
        // (yang bisa saja butuh Referer dan cookie halaman, atau sudah
        // kedaluwarsa sebelum unduhannya selesai).
        return "Stream terenkripsi AES-128: DLM mengunduh kuncinya dari URI di " +
            "playlist dan membuka segmennya sendiri.";
    }
    return "";
}

function renderSettings() {
    const toggle = document.getElementById("site-toggle");
    if (!toggle) {
        return;
    }
    const blocked = isSiteBlocked(state.host, state.settings.disabledSites);
    toggle.checked = blocked;
    toggle.disabled = !state.host;
    toggle.onchange = () => toggleSite(toggle.checked);
}

// ── aksi ───────────────────────────────────────────────────────────────────

function sendDirect() {
    if (!state.direct || !state.direct.url) {
        return;
    }
    // Referer dan nama usulan datang dari frame tempat video berada, yang
    // lebih tahu daripada tab untuk video di dalam iframe.
    sendUrl(state.direct.url, state.direct.referer, state.direct.filename_hint);
}

// Kirim berkas media atau manifest yang terlihat di jaringan. Referer-nya URL
// tab: request itu memang terjadi di halaman tersebut, dan banyak CDN menolak
// tanpanya.
function sendStream(stream, choice) {
    if (!canSend(stream, state.streams)) {
        return;
    }
    const referer = state.tab ? state.tab.url : "";
    const hint = hintFor(stream, state.tab);
    sendUrl(stream.url, referer, hint, ceilingFor(stream, choice));
}

// Batas bitrate (bit/detik) yang dikirim ke DLM, atau null untuk "otomatis".
//
// Panel mengirim SATU angka, bukan index atau URL variant: DLM membaca master
// playlist-nya sendiri dan mengambil kualitas terbaik yang tidak melewati
// angka itu. Bentuk ini tidak bergantung pada urutan variant yang sama di
// kedua sisi, dan tidak pernah gagal — kalau angkanya di bawah semua variant,
// DLM mengambil yang terkecil, bukan menolak unduhannya.
function ceilingFor(stream, choice) {
    if (!stream || stream.kind !== "hls") {
        return null;
    }
    const value = Number(choice);
    if (!Number.isFinite(value) || value <= 0) {
        return null;
    }
    return Math.floor(value);
}

// Tangga kualitas satu stream HLS, tinggi lebih dulu. [] berarti tidak ada
// yang bisa dipilih: bukan master playlist, manifest-nya gagal dibaca, atau
// tidak satu pun variant-nya menyebut angka bitrate.
function qualityOptions(stream) {
    if (!stream || stream.kind !== "hls") {
        return [];
    }
    const manifest = stream.manifest;
    if (!manifest || !manifest.isMaster || !Array.isArray(manifest.variants)) {
        return [];
    }
    const byAverage = usesAverage(manifest.variants);
    return manifest.variants
        .map((variant) => ({
            value: variantRate(variant, byAverage),
            label: qualityLabel(variant, byAverage)
        }))
        .filter((option) => option.value > 0)
        .sort((a, b) => b.value - a.value);
}

// Satuan bitrate seluruh tangga: sama dengan `rate_basis` di src/stream.rs.
//
// DLM membandingkan batas dari panel dengan rata-rata kalau SEMUA variant
// menyatakannya. Mengirim laju puncak di sini membuat batasnya terlalu longgar:
// memilih 720p (puncak 7 Mbps) bisa menghasilkan 1080p (rata-rata 5 Mbps).
function usesAverage(variants) {
    return variants.length > 0 && variants.every((v) => Number(v.averageBandwidth) > 0);
}

function variantRate(variant, byAverage) {
    return Number(byAverage ? variant.averageBandwidth : variant.bandwidth) || 0;
}

// Label satu variant: `1920x1080 5,0 Mbps`, atau `tanpa label` kalau master
// playlist-nya tidak menyebut resolusi maupun bitrate.
function qualityLabel(variant, byAverage) {
    const parts = [];
    if (variant.resolution) {
        parts.push(variant.resolution);
    }
    const speed = formatBandwidth(variantRate(variant, byAverage));
    if (speed) {
        parts.push(speed);
    }
    return parts.join(" ") || "tanpa label";
}

// Nama usulan untuk stream yang dikirim ke DLM, atau null.
//
// Untuk MANIFEST HLS judul halaman dipakai: nama turunan URL manifest hampir
// selalu `index.m3u8` atau token CDN, jadi tanpa usulan setiap unduhan HLS
// bernama `index.ts`, `index (1).ts`, dan seterusnya. DLM memperlakukannya
// sebagai usulan semata — Content-Disposition tetap menang, dan tabrakan nama
// diberi suffix sendiri.
//
// Untuk berkas media biasa kebijakan Fase 2 tidak berubah: TANPA hint, karena
// satu halaman bisa memuat beberapa berkas dan memberi semuanya judul halaman
// yang sama hanya menghasilkan bentrok nama di disk.
function hintFor(stream, tab) {
    if (!stream || stream.kind !== "hls") {
        return null;
    }
    const title = tab && typeof tab.title === "string" ? tab.title.trim() : "";
    return title || null;
}

function sendUrl(url, referer, filenameHint, maxBandwidth) {
    const message = {
        type: VIDEO_MESSAGE,
        url: url,
        referer: referer,
        filename_hint: filenameHint
    };
    // Batas bitrate hanya dikirim kalau user memilih. Mengirim 0 atau null
    // tidak sama dengan "tidak memilih": 0 adalah batas yang tidak bisa
    // dipenuhi variant mana pun, dan DLM akan turun ke kualitas terendah.
    if (maxBandwidth) {
        message.max_bandwidth = maxBandwidth;
    }
    try {
        chrome.runtime.sendMessage(message, (response) => {
            if (chrome.runtime.lastError) {
                setStatus("Gagal: " + chrome.runtime.lastError.message, true);
                return;
            }
            // background.js menjawab `ok` SEBELUM native host selesai bicara
            // dengan DLM, jadi keberhasilan sesungguhnya muncul sebagai
            // notifikasi. Bilang apa adanya di sini.
            const ok = Boolean(response && response.ok);
            setStatus(
                ok
                    ? "Diteruskan ke DLM — hasilnya muncul sebagai notifikasi"
                    : "Tidak dijawab background — coba muat ulang ekstensi",
                !ok
            );
        });
    } catch (error) {
        setStatus("Gagal: " + messageOf(error), true);
    }
}

function toggleSite(blocked) {
    if (!state.host) {
        return;
    }
    const sites = state.settings.disabledSites.filter(
        (site) => !(site === state.host || state.host.endsWith("." + site))
    );
    if (blocked) {
        sites.push(state.host);
    }
    state.settings.disabledSites = sites;
    persistSettings(() => {
        // Beri tahu background supaya deteksi berhenti/lanjut saat itu juga,
        // tanpa menunggu perubahan storage terbaca.
        try {
            chrome.runtime.sendMessage(
                {
                    type: RELOAD_STREAMS,
                    tabId: state.tab ? state.tab.id : null,
                    settings: state.settings
                },
                () => {
                    if (chrome.runtime.lastError) {
                        // Tidak fatal: perubahan storage tetap terbaca
                        // belakangan. Daftar di panel dibiarkan apa adanya.
                        return;
                    }
                    // Baca ulang supaya panel menampilkan keadaan yang sama
                    // dengan background sesudah pengecualian diterapkan.
                    loadStreams();
                }
            );
        } catch (error) {
            // Sama: storage adalah sumber kebenaran, pesan ini hanya percepatan.
        }
        setStatus(
            blocked ? "Deteksi dimatikan untuk " + state.host : "Deteksi dinyalakan kembali"
        );
    });
}

function persistSettings(done) {
    if (!chrome.storage || !chrome.storage.sync) {
        setStatus("Browser ini tidak menyediakan penyimpanan preferensi", true);
        return;
    }
    const payload = {};
    payload[SETTINGS_KEY] = state.settings;
    try {
        chrome.storage.sync.set(payload, () => {
            if (chrome.runtime.lastError) {
                setStatus("Gagal menyimpan: " + chrome.runtime.lastError.message, true);
                return;
            }
            if (typeof done === "function") {
                done();
            }
        });
    } catch (error) {
        setStatus("Gagal menyimpan: " + messageOf(error), true);
    }
}

function copyText(text, successMessage) {
    if (navigator.clipboard && navigator.clipboard.writeText) {
        navigator.clipboard.writeText(text).then(
            () => setStatus(successMessage),
            () => {
                const ok = fallbackCopy(text);
                setStatus(ok ? successMessage : "Gagal menyalin", !ok);
            }
        );
        return;
    }
    const ok = fallbackCopy(text);
    setStatus(ok ? successMessage : "Gagal menyalin", !ok);
}

function fallbackCopy(text) {
    const area = document.createElement("textarea");
    area.value = text;
    area.setAttribute("readonly", "");
    area.style.position = "fixed";
    area.style.top = "-1000px";
    area.style.opacity = "0";
    document.body.appendChild(area);
    area.select();
    let ok = false;
    try {
        ok = document.execCommand("copy");
    } catch (error) {
        ok = false;
    }
    document.body.removeChild(area);
    return ok;
}

function setStatus(text, isError) {
    const node = document.getElementById("status");
    if (!node) {
        return;
    }
    node.textContent = text || "";
    node.style.color = isError ? "#c92a2a" : "";
}

// ── format ─────────────────────────────────────────────────────────────────

function pad(value) {
    return value < 10 ? "0" + value : String(value);
}

function formatDuration(seconds) {
    const total = Math.round(Number(seconds) || 0);
    if (total <= 0) {
        return "";
    }
    const hours = Math.floor(total / 3600);
    const minutes = Math.floor((total % 3600) / 60);
    const secs = total % 60;
    if (hours > 0) {
        return hours + "j " + pad(minutes) + "m";
    }
    if (minutes > 0) {
        return minutes + "m " + pad(secs) + "d";
    }
    return secs + " detik";
}

function formatBandwidth(bps) {
    const value = Number(bps) || 0;
    if (value <= 0) {
        return "";
    }
    const mbps = value / 1000000;
    return (mbps >= 10 ? mbps.toFixed(0) : mbps.toFixed(1)) + " Mbps";
}

function messageOf(error) {
    if (error && error.message) {
        return error.message;
    }
    return String(error);
}
