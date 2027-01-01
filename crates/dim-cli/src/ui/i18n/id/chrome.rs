pub fn lookup(english: &str) -> Option<&'static str> {
    Some(match english {
        "Done" => "Selesai",
        "Account sharing changed." => "Status berbagi akun berubah.",
        "Dim account remote access" => "Akses jarak jauh akun Dim",
        "Add device" => "Tambah perangkat",
        "Authorized devices" => "Perangkat yang diizinkan",
        "Allow connections" => "Izinkan koneksi",
        "Revoke all local pairings" => "Cabut semua pemasangan lokal",
        "Disconnect LAN and Tailscale terminals and require pairing again?" => {
            "Putuskan terminal LAN dan Tailscale dan wajibkan pemasangan ulang?"
        }
        "Account sharing is unavailable in this build." => {
            "Akses jarak jauh akun tidak tersedia dalam versi ini."
        }
        "Authorize and enable" => "Izinkan dan aktifkan",
        "Enable a connection method first." => "Aktifkan metode koneksi terlebih dahulu.",
        "No authorized devices" => "Belum ada perangkat yang diizinkan",
        "Lists Dim-account authorizations only; LAN and Tailscale pairings stay under their own method." => {
            "Hanya menampilkan otorisasi akun Dim; pemasangan LAN dan Tailscale tetap di metodenya."
        }
        "Revoke access" => "Cabut akses",
        "Device authorization" => "Izin perangkat",
        "Revoke access?" => "Cabut akses?",
        "Paired computers" => "Komputer terpasang",
        "Paired computer" => "Komputer terpasang",
        "Pre-upgrade pairings (shared credential)" => {
            "Pemasangan sebelum pembaruan (kredensial bersama)"
        }
        "Online" => "Daring",
        "Offline" => "Luring",
        "Removing" => "Menghapus",
        "Never" => "Belum pernah",
        "LAN / Tailscale" => "LAN / Tailscale",
        "Lists computers paired via LAN or Tailscale." => {
            "Menampilkan komputer yang dipasangkan melalui LAN atau Tailscale."
        }
        "No paired computers" => "Belum ada komputer terpasang",
        "Method: {method}" => "Metode: {method}",
        "Status: {status}" => "Status: {status}",
        "Paired: {time}" => "Dipasangkan: {time}",
        "Last connected: {time}" => "Terakhir terhubung: {time}",
        "Remove computer" => "Hapus komputer",
        "Remove computer?" => "Hapus komputer?",
        "Disconnects this computer and requires pairing again. Other paired computers stay connected." => {
            "Memutus koneksi komputer ini dan memerlukan pemasangan ulang. Komputer terpasang lainnya tetap terhubung."
        }
        "Show QR code" => "Tampilkan kode QR",
        "Account invitation" => "Undangan akun",
        "Generate a new code" => "Buat kode baru",
        "Device authorized" => "Perangkat diizinkan",
        "Enlarge the terminal to show the QR code." => {
            "Perbesar terminal untuk menampilkan kode QR."
        }
        "Space toggle · Enter open · Esc back" => "Spasi alihkan · Enter buka · Esc kembali",
        "↑↓ move · Enter select · Esc back" => "↑↓ pindah · Enter pilih · Esc kembali",
        "Sharing helper stopped." => "Proses berbagi berhenti.",
        "Your Dim plan has expired; Dim-hosted models are unavailable" => {
            "Paket Dim Anda telah kedaluwarsa. Model yang dihosting Dim tidak tersedia."
        }
        "Renew your Dim plan: {url}" => "Perpanjang paket Dim Anda: {url}",
        "Computers" => "Komputer",
        "Reconnect {name}" => "Sambungkan kembali ke {name}",
        "Resume this view" => "Lanjutkan tampilan ini",
        "Current" => "Saat ini",
        "Ctrl+X forget pairing" => "Ctrl+X lupakan pemasangan",
        "Forget the saved pairing for {name}?" => "Lupakan pemasangan yang tersimpan untuk {name}?",
        "Remembered" => "Tersimpan",
        "Pairing required" => "Perlu pemasangan",
        "New pairing code" => "Kode pemasangan baru",
        "Pairing code" => "Kode pemasangan",
        "Revoke all pairings" => "Cabut semua pemasangan",
        "Disconnect all shared terminals and require pairing again?" => {
            "Putuskan semua terminal bersama dan wajibkan pemasangan ulang?"
        }
        "Valid for five minutes and one computer." => "Berlaku lima menit untuk satu komputer.",
        "Pairing code expired." => "Kode pemasangan kedaluwarsa.",
        "Enter the pairing code shown on the other computer" => {
            "Masukkan kode pemasangan yang ditampilkan di komputer lain"
        }
        "Pairing code is invalid or expired. Generate a new code on the other computer." => {
            "Kode tidak valid atau kedaluwarsa. Buat kode baru di komputer lain."
        }
        "Pairing was reset. Generate a new code on the other computer." => {
            "Pemasangan telah direset. Buat kode baru di komputer lain."
        }
        "Add by address…" => "Tambahkan lewat alamat…",
        "Connection method" => "Metode koneksi",
        "Backend" => "Backend",
        "Allowed node or tag" => "Node atau tag yang diizinkan",
        "Backend (system or node hostname)" => "Backend (system atau nama host node)",
        "Pairing" => "Pemasangan",
        "Terminal" => "Terminal",
        "Ready" => "Siap",
        "Starting…" => "Memulai…",
        "Tailscale is not running" => "Tailscale tidak berjalan",
        "Sign in to Tailscale" => "Masuk ke Tailscale",
        "Tailscale node key expired" => "Kunci node Tailscale kedaluwarsa",
        "Choose an allowed node or tag" => "Pilih node atau tag yang diizinkan",
        "LAN or Tailscale" => "LAN atau Tailscale",
        "Connecting…" => "Menyambungkan…",
        "New session…" => "Sesi baru…",
        "Choose a directory" => "Pilih direktori",
        "Drives" => "Drive",
        "Parent" => "Direktori induk",
        "PROJECTS" => "PROYEK",
        "RECENT SESSIONS" => "SESI TERBARU",
        "1 session · {time}" => "1 sesi · {time}",
        "{count} sessions · {time}" => "{count} sesi · {time}",
        "New session in this project" => "Sesi baru di proyek ini",
        "Enter open · N new session · Esc back" => "Enter buka · N sesi baru · Esc kembali",
        "Enter open · Esc back" => "Enter buka · Esc kembali",
        "Enter open · Ctrl+S start here · Esc back" => {
            "Enter buka · Ctrl+S mulai di sini · Esc kembali"
        }
        "Set TS_AUTHKEY for embedded node" => "Atur TS_AUTHKEY untuk node tertanam",
        "No other computers found." => "Tidak ada komputer lain yang ditemukan.",
        "Other computer: enable sharing (dimcode share enable). LAN discovery uses mDNS on the same network. For Tailscale, run dimcode share method tailscale on, dimcode share tailscale allow <node|tag>, and tag the host with tag:dim-share." => {
            "Komputer lain: aktifkan berbagi (dimcode share enable). Penemuan LAN menggunakan mDNS pada jaringan yang sama. Untuk Tailscale, jalankan dimcode share method tailscale on, dimcode share tailscale allow <node|tag>, lalu beri tag tag:dim-share pada host."
        }
        "This computer: start Tailscale (tailscaled) to discover or reach Tailscale computers." => {
            "Komputer ini: jalankan Tailscale (tailscaled) untuk menemukan atau menghubungi komputer Tailscale."
        }
        "This computer: sign in to Tailscale (tailscale up) to discover or reach Tailscale computers." => {
            "Komputer ini: masuk ke Tailscale (tailscale up) untuk menemukan atau menghubungi komputer Tailscale."
        }
        "This computer: renew the expired Tailscale node key (tailscale up)." => {
            "Komputer ini: perbarui kunci node Tailscale yang kedaluwarsa (tailscale up)."
        }
        "This computer: set TS_AUTHKEY to enroll the embedded Tailscale node, or switch backend to system." => {
            "Komputer ini: atur TS_AUTHKEY untuk mendaftarkan node Tailscale tertanam, atau ubah backend ke system."
        }
        "This computer: Tailscale is ready; peers need tag:dim-share in ACLs for discovery, or use Add by address…." => {
            "Komputer ini: Tailscale siap; peer memerlukan tag:dim-share pada ACL agar ditemukan, atau gunakan Tambah lewat alamat…."
        }
        "This computer: Tailscale is not running. Start Tailscale (tailscaled) or configure an embedded backend with dimcode share tailscale backend <hostname>." => {
            "Komputer ini: Tailscale tidak berjalan. Jalankan Tailscale (tailscaled) atau atur backend tertanam dengan dimcode share tailscale backend <hostname>."
        }
        "This computer: Tailscale is not signed in. Run tailscale up, or set TS_AUTHKEY for an embedded node." => {
            "Komputer ini: Tailscale belum masuk. Jalankan tailscale up, atau atur TS_AUTHKEY untuk node tertanam."
        }
        "This computer: Tailscale node key expired. Run tailscale up to renew it." => {
            "Komputer ini: kunci node Tailscale kedaluwarsa. Jalankan tailscale up untuk memperbaruinya."
        }
        "This computer: enter the other computer's MagicDNS name instead of a raw Tailscale IPv6 address." => {
            "Komputer ini: masukkan nama MagicDNS komputer lain, bukan alamat IPv6 Tailscale mentah."
        }
        "This computer: enter a Tailscale MagicDNS name or IPv4 address (for example, host.tailnet.ts.net or 100.x.y.z)." => {
            "Komputer ini: masukkan nama MagicDNS atau alamat IPv4 Tailscale (misalnya, host.tailnet.ts.net atau 100.x.y.z)."
        }
        "This computer: embedded Tailscale node needs TS_AUTHKEY to sign in." => {
            "Komputer ini: node Tailscale tertanam memerlukan TS_AUTHKEY untuk masuk."
        }
        "Other computer: Tailscale sharing is off. Run dimcode share enable and dimcode share method tailscale on." => {
            "Komputer lain: berbagi Tailscale mati. Jalankan dimcode share enable dan dimcode share method tailscale on."
        }
        "Other computer: allow this computer with dimcode share tailscale allow <this node or tag>." => {
            "Komputer lain: izinkan komputer ini dengan dimcode share tailscale allow <node atau tag ini>."
        }
        "Other computer: Tailscale host not found. Check its MagicDNS name or IPv4 address and ensure both computers are on the same tailnet." => {
            "Komputer lain: host Tailscale tidak ditemukan. Periksa nama MagicDNS atau alamat IPv4 dan pastikan kedua komputer berada di tailnet yang sama."
        }
        "Other computer: could not connect over Tailscale. On the other computer, run dimcode share enable, dimcode share method tailscale on, and dimcode share tailscale allow <this node or tag>." => {
            "Komputer lain: tidak dapat terhubung lewat Tailscale. Di komputer lain, jalankan dimcode share enable, dimcode share method tailscale on, dan dimcode share tailscale allow <node atau tag ini>."
        }
        "Other computer: incompatible Dim sharing version. Update dimcode on both computers." => {
            "Komputer lain: versi berbagi Dim tidak kompatibel. Perbarui dimcode di kedua komputer."
        }
        "Other computer: saved computer identity changed. Press Ctrl+X on the computer to forget its pairing, then pair again." => {
            "Komputer lain: identitas komputer yang tersimpan telah berubah. Tekan Ctrl+X pada komputer itu untuk melupakan pemasangan, lalu pasangkan lagi."
        }
        "Live now" => "Aktif sekarang",
        "Live now ({count})" => "Aktif sekarang ({count})",
        "Loading live sessions..." => "Memuat sesi aktif...",
        "No sessions are running on this computer." => {
            "Tidak ada sesi yang berjalan di komputer ini."
        }
        "No sessions are running on {name}." => "Tidak ada sesi yang berjalan di {name}.",
        "Live sessions are not available on this server version." => {
            "Sesi aktif tidak tersedia di versi server ini."
        }
        "Enter attach · Ctrl+R refresh · Esc back" => {
            "Enter sambungkan · Ctrl+R muat ulang · Esc kembali"
        }
        "attached" => "terhubung",
        "(current)" => "(saat ini)",
        "Enter a path…" => "Masukkan jalur…",
        "Computer address" => "Alamat komputer",
        "Directory path" => "Jalur direktori",
        "Remember on this computer" => "Ingat di komputer ini",
        "Enter confirm · Esc back" => "Enter konfirmasi · Esc kembali",
        "choose a computer and session" => "pilih komputer dan sesi",
        "Finding computers…" => "Mencari komputer…",
        "No computers" => "Tidak ada komputer",
        "This computer" => "Komputer ini",
        "Remote access" => "Akses jarak jauh",
        "Allow connections to this computer" => "Izinkan koneksi ke komputer ini",
        "Computer name" => "Nama komputer",
        "Addresses" => "Alamat",
        "y confirm · Esc cancel" => "y konfirmasi · Esc batal",
        "Enter save · Esc cancel" => "Enter simpan · Esc batal",
        "Loading…" => "Memuat…",
        "Beginning of conversation" => "Awal percakapan",
        "Tab / Enter complete" => "Tab / Enter lengkapi",
        "Queue" => "Antrean",
        "Export session" => "Ekspor sesi",
        "Enter steer · x delete held · Esc close" => {
            "Enter steer · x hapus pesan tertahan · Esc tutup"
        }
        "No queued messages." => "Tidak ada pesan dalam antrean.",
        "Held · awaiting application" => "Ditahan · menunggu penerapan",
        "Held" => "Ditahan",
        "Unread" => "Belum dibaca",
        "Enter export · Esc cancel" => "Enter ekspor · Esc batal",
        "Messages with attachments stay queued; use /queue to steer or delete them" => {
            "Pesan dengan lampiran tetap dalam antrean; gunakan /queue untuk steer atau menghapusnya"
        }
        "/queue · Shift+← edit last · empty: {key} steer · Ctrl+Enter send now" => {
            "/queue · Shift+← edit terakhir · draf kosong: {key} untuk steer · Ctrl+Enter kirim sekarang"
        }
        "+{count} more · {hint}" => "+{count} lagi · {hint}",
        "steer or delete queued messages" => "steer atau hapus pesan dalam antrean",
        "export this conversation" => "ekspor percakapan ini",
        "copy the last assistant message as Markdown" => {
            "salin pesan terakhir asisten sebagai Markdown"
        }
        "No assistant message to copy." => "Tidak ada pesan asisten untuk disalin.",
        "Copied the last assistant message as Markdown." => {
            "Pesan terakhir asisten telah disalin sebagai Markdown."
        }
        "Copy request sent to terminal." => "Permintaan salin telah dikirim ke terminal.",
        "Could not copy: clipboard unavailable." => "Gagal menyalin: papan klip tidak tersedia.",
        "Usage: /copy" => "Penggunaan: /copy",
        "The centre moved before /copy ran; nothing was copied" => {
            "Tampilan berubah sebelum /copy dijalankan. Tidak ada yang disalin."
        }
        "That message has already left the queue." => "Pesan itu sudah keluar dari antrean.",
        "Exported {format}: {path}" => "{format} diekspor: {path}",
        "Enter output / interrupt member · x stop command · Esc close" => {
            "Enter output / interupsi anggota · x stop perintah · Esc tutup"
        }
        "Enter output / interrupt member · x stop command · Ctrl+X stop all · Esc close" => {
            "Enter output / interupsi anggota · x stop perintah · Ctrl+X stop semua · Esc tutup"
        }
        "Loading branch history... Stop-all unavailable" => {
            "Memuat riwayat cabang… Stop-semua tak tersedia"
        }
        "Branch history failed; reopen to retry" => "Riwayat cabang gagal; coba buka ulang",
        "Branch history is incomplete; stop-all unavailable" => {
            "Riwayat cabang belum lengkap; stop-semua tak tersedia"
        }
        "Running" => "Berjalan",
        "Lines" => "Jalur",
        "Enter show · p continue from here · x end it · Esc close" => {
            "Enter lihat · p lanjutkan dari sini · x akhiri · Esc tutup"
        }
        "Main line" => "jalur utama",
        "Start" => "titik awal",
        "the default branch and the lines it continues from stay open; continue on another line first" => {
            "Jalur default dan jalur yang dilanjutkannya tetap terbuka; lanjutkan dulu di jalur lain"
        }
        "The old default branch stays open and keeps the lines it opened. The root keeps its own right to open a line in either direction." => {
            "Jalur default lama tetap terbuka dan menyimpan jalur yang telah dibukanya. Akar mempertahankan haknya sendiri untuk membuka jalur ke dua arah."
        }
        "The old default branch stays open and keeps the lines it opened. The two lines swap the right to open a line." => {
            "Jalur default lama tetap terbuka dan menyimpan jalur yang telah dibukanya. Kedua jalur bertukar hak untuk membuka jalur."
        }
        "This session has no lines." => "Sesi ini belum punya jalur.",
        "No matching lines." => "Tidak ada jalur yang cocok.",
        "the session itself" => "sesi itu sendiri",
        "working" => "bekerja",
        "ended itself" => "berakhir sendiri",
        "ended by an operation" => "diakhiri operasi",
        "ended with {id}" => "diakhiri bersama {id}",
        "creation failed" => "pembuatan gagal",
        "shown" => "ditampilkan",
        "line" => "jalur",
        "line {id}" => "jalur {id}",
        "jump to a message of the shown line" => "lompat ke pesan di jalur yang tampil",
        "Timeline" => "Linimasa",
        "Enter actions · Esc close" => "Enter tindakan · Esc tutup",
        "Timeline actions" => "Tindakan linimasa",
        "↑↓ select · Enter confirm · Esc cancel" => "↑↓ pilih · Enter konfirmasi · Esc batal",
        "Jump to message" => "Lompat ke pesan",
        "Edit as a new draft" => "Ubah sebagai draf baru",
        "Quote message" => "Kutip pesan",
        "Create branch from here" => "Buat cabang dari sini",
        "Before this message" => "Sebelum pesan ini",
        "Fork session" => "Fork sesi",
        "1. Create fork" => "1. Buat fork",
        "2. Cancel" => "2. Batal",
        "Creates a new session; the current session stays unchanged." => {
            "Membuat sesi baru; sesi saat ini tidak berubah."
        }
        "No messages yet." => "Belum ada pesan.",
        "Already on screen above; /tui jumps to it" => "Sudah ada di atas; /tui langsung lompat",
        "{count} earlier messages · Enter or click to load" => {
            "{count} pesan lama · Enter atau klik untuk memuat"
        }
        "follow, talk to and end this session's lines" => {
            "ikuti, ajak bicara, dan akhiri jalur sesi ini"
        }
        "End line {id}?" => "Akhiri jalur {id}?",
        "y end it" => "y akhiri",
        "n cancel" => "n batal",
        "main is the session itself; a line ends, main does not" => {
            "main adalah sesi itu sendiri; jalur bisa berakhir, main tidak"
        }
        "Line has ended:" => "Jalur sudah berakhir:",
        "Esc close" => "Esc tutup",
        "/{name} needs {argument}" => "/{name} memerlukan {argument}",
        "/{name} takes text only; remove {label} to send" => {
            "/{name} hanya menerima teks; hapus {label} untuk mengirim"
        }
        "e edit · b branch · f fork" => "e ubah · b cabang · f fork",
        "[Copy]" => "[Salin]",
        "[Copy with attachments]" => "[Salin dengan lampiran]",
        "e edit" => "e ubah",
        "Fork the session before “{message}”?" => "Fork sesi sebelum “{message}”?",
        "Fork the session after the last turn?" => "Fork sesi setelah giliran terakhir?",
        "⑂ new line from {id} · Esc cancel" => "⑂ jalur baru dari {id} · Esc batal",
        "⑂ new line from {id}" => "⑂ jalur baru dari {id}",
        "Title (optional)" => "Judul (opsional)",
        "Task" => "Tugas",
        "Tab switch field · Enter open · Esc cancel" => {
            "Tab pindah kolom · Enter buka · Esc batal"
        }
        "Line title must be a single line" => "Judul jalur harus satu baris",
        "Line title must be at most {limit} characters" => "Judul jalur maksimal {limit} karakter",
        "A fork copies main; b opens a line here" => {
            "Fork hanya menyalin main; b membuka jalur di sini"
        }
        "A line opens from text; images and files were not included" => {
            "Jalur dibuka dengan teks; gambar dan file tidak disertakan"
        }
        "No finished turn to cut at yet" => "Belum ada giliran selesai untuk dipotong",
        "forked {id} · {count} messages" => "fork {id} · {count} pesan",
        "after message {count}" => "setelah pesan {count}",
        "open a line from the end of the shown line" => {
            "buka jalur dari akhir jalur yang ditampilkan"
        }
        "fork the session at its last finished turn" => {
            "fork sesi pada giliran terakhir yang selesai"
        }
        "rename this session" => "ganti nama sesi ini",
        "Renamed to {title}" => "Diganti namanya menjadi {title}",
        "The Session is now untitled." => "Sesi ini sekarang tanpa judul.",
        "The report preview expired. Prepare it again." => {
            "Pratinjau laporan sudah kedaluwarsa. Siapkan ulang."
        }
        "This daemon does not support renaming Sessions" => {
            "Daemon ini tidak mendukung penggantian nama Sesi"
        }
        "Renaming failed" => "Penggantian nama gagal",
        "Delete \"{name}\"?" => "Hapus \"{name}\"?",
        "Deleted {name}." => "{name} dihapus.",
        "Nothing was removed: no stored Session {name}." => {
            "Tidak ada yang dihapus: tidak ada Sesi tersimpan {name}."
        }
        "Delete failed" => "Penghapusan gagal",
        "This daemon does not support deleting Sessions" => {
            "Daemon ini tidak mendukung penghapusan Sesi"
        }
        "Starting" => "Memulai",
        "Delegation result" => "Hasil delegasi",
        "Enter details · x stop selected · Ctrl+X stop all · Esc close" => {
            "Enter detail · x stop terpilih · Ctrl+X stop semua · Esc tutup"
        }
        "x interrupt member · Esc back" => "x interupsi anggota · Esc kembali",
        "read-only" => "hanya-baca",
        "Member Session" => "Sesi Anggota",
        "Loading conversation..." => "Memuat percakapan…",
        "No conversation yet" => "Belum ada percakapan",
        "Observing conversation" => "Mengamati percakapan",
        "Conversation unavailable" => "Percakapan tak tersedia",
        "Session closed" => "Sesi ditutup",
        "Member conversation" => "Percakapan anggota",
        "x stop command · Esc back" => "x stop perintah · Esc kembali",
        "x stop command · Esc close" => "x stop perintah · Esc tutup",
        "x stop workflow · Esc close" => "x stop workflow · Esc tutup",
        "Esc back" => "Esc kembali",
        "Tail preview - last 2,000 lines / 50 KiB" => "Pratinjau akhir - 2.000 baris / 50 KiB",
        "Loading output..." => "Memuat output…",
        "No output yet" => "Belum ada output",
        "Live output unavailable" => "Output langsung tak tersedia",
        "Live output unavailable in this profile" => "Output langsung tak tersedia di profil ini",
        "Output read failed" => "Gagal baca output",
        "Completed" => "Selesai",
        "Failed" => "Gagal",
        "Cancelled" => "Dibatalkan",
        "workflow" => "alur kerja",
        "Stopping" => "Menghentikan",
        "Stopped" => "Dihentikan",
        "Interrupted" => "Diinterupsi",
        "last observed" => "terakhir diamati",
        "Loading Workflow runs... Stop-all unavailable" => {
            "Memuat run Workflow… Stop-semua tak tersedia"
        }
        "Workflow: last observed; refresh failed, reopen to retry" => {
            "Workflow: terakhir diamati; refresh gagal, coba buka ulang"
        }
        "Workflow runs unavailable; reopen to retry" => {
            "Run Workflow tak tersedia; coba buka ulang"
        }
        "The selected Workflow run is no longer available" => "Run Workflow terpilih sudah tak ada",
        "Workflow inventory is incomplete; stop-all unavailable" => {
            "Daftar Workflow belum lengkap; stop-semua tak tersedia"
        }
        "Workflow stop unavailable" => "Stop Workflow tak tersedia",
        "Run no longer available; last observed record" => {
            "Run sudah tak ada; catatan terakhir diamati"
        }
        "x stop workflow · Esc back" => "x stop workflow · Esc kembali",
        "Run" => "Run",
        "Source" => "Sumber",
        "Stages" => "Tahap",
        "result" => "hasil",
        "Log" => "Log",
        "Report" => "Laporan",
        "waiting" => "menunggu",
        "launching" => "memulai",
        "completed" => "selesai",
        "failed" => "gagal",
        "stopped" => "dihentikan",
        "skipped" => "dilewati",
        "lost" => "hilang",
        "none" => "tak ada",
        "pending" => "tertunda",
        "delivered" => "terkirim",
        "undeliverable" => "tak terkirim",
        "Agent is starting; no member Session to stop yet" => {
            "Agen memulai; belum ada Sesi anggota untuk dihentikan"
        }
        "Provider members are controlled by the leader; no stop here" => {
            "Anggota provider diatur pemimpin; tak bisa stop di sini"
        }
        "Provider members have no conversation to open here" => {
            "Anggota provider tak punya percakapan di sini"
        }
        "That delegation is no longer in this transcript" => {
            "Delegasi itu sudah tak ada di transkrip ini"
        }
        "Member model" => "Model anggota",
        "No model observed" => "Model belum teramati",
        "Observing member..." => "Mengamati anggota…",
        "{model} (observation unavailable)" => "{model} (pengamatan tak tersedia)",
        "{model} (Session closed)" => "{model} (Sesi ditutup)",
        "{model} (last observed)" => "{model} (terakhir diamati)",
        "Agent: {name}" => "Agen: {name}",
        "Provider member: {name}" => "Anggota provider: {name}",
        "Task: {task}" => "Tugas: {task}",
        "Activity: {activity}" => "Aktivitas: {activity}",
        "Activity: not observed on this attachment" => "Aktivitas: tak teramati di koneksi ini",
        "Result: {result}" => "Hasil: {result}",
        "Controlled by the leader" => "Diatur pemimpin",
        "› Open member conversation" => "› Buka percakapan anggota",
        "Not started" => "Belum dimulai",
        "Reason: {reason}" => "Alasan: {reason}",
        "Copied to clipboard" => "Disalin ke clipboard",
        "Copy shortened for privacy." => "Salinan dipersingkat demi privasi.",
        "Opened link" => "Tautan dibuka",
        "Link: {url}" => "Tautan: {url}",
        "Not available" => "Tak tersedia",
        "Compaction window" => "Jendela pemadatan",
        "Enter edit · r reset" => "Enter ubah · r reset",
        "↑↓ move · Esc close" => "↑↓ pindah · Esc tutup",
        "Compaction window: {error}" => "Jendela pemadatan: {error}",
        "Enter save the saved preference · Esc cancel" => {
            "Enter simpan preferensi tersimpan · Esc batal"
        }
        "set at startup" => "ditetapkan saat mulai",
        "raised to the floor" => "dinaikkan ke batas bawah",
        "over capacity" => "melebihi kapasitas",
        "{effective} · saved {literal} ({reason})" => {
            "{effective} · tersimpan {literal} ({reason})"
        }
        "Compaction settings are not available" => "Pengaturan pemadatan tak tersedia",
        "Compaction window {configured} raised to the shaping floor {tokens} for the current model" => {
            "Jendela pemadatan {configured} dinaikkan ke batas minimum pembentukan {tokens} untuk model saat ini"
        }
        "files changed  {count}" => "file diubah  {count}",
        "active session" => "sesi aktif",
        "new-session draft" => "draf sesi baru",
        "Tool approvals: {title} ({target})" => "Persetujuan tool: {title} ({target})",
        "Reconnecting to App Server…" => "Menyambungkan ulang ke App Server…",
        "Reconnecting to App Server… draft kept" => {
            "Menyambungkan ulang ke App Server… draf disimpan"
        }
        "Reconnected to App Server." => "Tersambung ulang ke App Server.",
        "Reconnected to App Server; previous turn interrupted. Continue below." => {
            "Tersambung ulang ke App Server; giliran sebelumnya terganggu. Lanjutkan di bawah."
        }
        "Disconnected · draft kept" => "Terputus · draf disimpan",
        "The App Server closed this interface: {reason}" => {
            "App Server menutup antarmuka ini: {reason}"
        }
        "Could not open this Session; draft kept. Exit and run: {command}" => {
            "Sesi ini tidak dapat dibuka; draf disimpan. Keluar lalu jalankan: {command}"
        }
        "Could not open this Session; draft kept. Exit and resume this Session." => {
            "Sesi ini tidak dapat dibuka; draf disimpan. Keluar lalu lanjutkan Sesi ini."
        }
        "Could not open this Session; draft kept. Exit and start again." => {
            "Sesi ini tidak dapat dibuka; draf disimpan. Keluar lalu mulai lagi."
        }
        "Could not open this Session · draft kept" => {
            "Sesi ini tidak dapat dibuka · draf disimpan"
        }
        "Disconnected; draft kept. Exit and resume this Session." => {
            "Terputus; draf disimpan. Keluar lalu lanjutkan Sesi ini."
        }
        "Cannot open this Session; draft kept." => "Sesi ini tidak dapat dibuka; draf disimpan.",
        "Disconnected; draft kept. Exit and run: {command}" => {
            "Terputus; draf disimpan. Keluar lalu jalankan: {command}"
        }
        "Disconnected; command outcome unknown" => "Terputus; hasil perintah tak diketahui",
        "Message queued" => "Pesan diantrekan",
        "Run a shell command · Esc to exit" => "Jalankan perintah shell · Esc keluar",
        "! shell mode" => "! mode shell",
        "!! shell mode · not sent to the model" => "!! mode shell · tak dikirim ke model",
        "Leave shell mode to quote a message" => "Keluar mode shell untuk kutip pesan",
        "A shell command is already running" => "Perintah shell masih berjalan",
        "Running… · Ctrl+C to interrupt · {seconds}s" => {
            "Berjalan… · Ctrl+C interupsi · {seconds}s"
        }
        "exit code {code}" => "kode keluar {code}",
        "killed by {signal}" => "dihentikan oleh {signal}",
        "interrupted" => "diinterupsi",
        "done" => "selesai",
        "failed: {reason}" => "gagal: {reason}",
        "Shell output was not recorded: {reason}" => "Output shell tak tercatat: {reason}",
        "Shell: {reason}" => "Shell: {reason}",
        "Reading clipboard…" => "Membaca clipboard…",
        "Reading image…" => "Membaca gambar…",
        "Wait for the image insertion before sending" => {
            "Tunggu penyisipan gambar sebelum mengirim"
        }
        "The image could not be read" => "Gambar tidak dapat dibaca",
        "An image is still being inserted; paste again when it is in" => {
            "Gambar masih disisipkan; tempel lagi setelah selesai"
        }
        "The clipboard is still being inserted; paste again when it is in" => {
            "Clipboard masih disisipkan; tempel lagi setelah selesai"
        }
        "Clipboard: {reason}" => "Clipboard: {reason}",
        "Wait for clipboard insertion before sending" => {
            "Tunggu clipboard disisipkan sebelum kirim"
        }
        "A submission accepts at most 20 images" => "Maks. 20 gambar per kiriman",
        "first frame" => "hanya frame pertama",
        "re-encoded" => "dikodekan ulang",
        "The current model does not accept images; remove {label} to send" => {
            "Model ini tak menerima gambar; hapus {label} untuk kirim"
        }
        "Files" => "File",
        "Searching…" => "Mencari…",
        "type filter · enter select · esc back · closes at /" => {
            "ketik filter · enter pilih · esc kembali · tutup di /"
        }
        "↑↓ select · enter/tab insert · esc close" => {
            "↑↓ pilih · enter/tab sisip · esc tutup"
        }
        "not sent to the model" => "tak dikirim ke model",
        "… {count} more lines" => "… {count} baris lagi",
        "… {count} earlier lines" => "… {count} baris sebelumnya",
        "Interrupt requested; Ctrl+C again to exit" => {
            "Interupsi diminta; Ctrl+C lagi untuk keluar"
        }
        "Press Ctrl+C again to exit" => "Ctrl+C lagi untuk keluar",
        "User interrupted the run." => "Run diinterupsi pengguna.",
        "Could not save the language: {error}" => "Gagal simpan bahasa: {error}",
        "Language set to {locale}" => "Bahasa diatur ke {locale}",
        "Language set to system default" => "Bahasa diatur ke bawaan sistem",
        "Connected {provider}" => "{provider} terhubung",
        "Opened {url}" => "Membuka {url}",
        "Tool details not saved: {error}" => "Detail tool tak disimpan: {error}",
        "Thinking details not saved: {error}" => "Detail pemikiran tak disimpan: {error}",
        "/{name} needs a session — send a message first" => {
            "/{name} perlu sesi — kirim pesan dulu"
        }
        "Nothing is running" => "Tak ada yang berjalan",
        "No queued message" => "Antrean kosong",
        "Only in fullscreen (/tui)" => "Hanya di layar penuh (/tui)",
        "new session" => "sesi baru",
        "resumed {id} · {count} messages" => "lanjut {id} · {count} pesan",
        "Earlier messages · {key}" => "Pesan sebelumnya · {key}",
        "Clears terminal output from before Dim started" => {
            "Menghapus keluaran terminal sebelum Dim dimulai"
        }
        "Error: {message}" => "Error: {message}",
        "working…  {elapsed}" => "bekerja…  {elapsed}",
        "thinking…  {elapsed}" => "berpikir…  {elapsed}",
        "Ask anything... · Ctrl+J newline" => "Tanya apa saja… · Ctrl+J baris baru",
        "Earlier history · {id} · {count} messages" => "Riwayat lama · {id} · {count} pesan",
        "No active session" => "Tak ada sesi aktif",
        "answer required" => "perlu jawaban",
        "permission required" => "perlu izin",
        "shift+← edit last · ctrl+s steer now" => "shift+← edit terakhir · ctrl+s steer kini",
        "+{count} more · shift+← edit last · ctrl+s steer now" => {
            "+{count} lagi · shift+← edit terakhir · ctrl+s steer kini"
        }
        "Queue ({count})" => "Antrean ({count})",
        "Thinking…" => "Berpikir…",
        "Thought" => "Berpikir",
        "Thought for {duration}" => "Berpikir {duration}",
        "Welcome to DIM {version}!" => "Selamat datang di DIM {version}!",
        "Type / for commands · Ctrl+P for the palette" => "Ketik / untuk perintah · Ctrl+P palet",
        "Workspace" => "Workspace",
        "Git branch" => "Cabang Git",
        "Bye!" => "Sampai jumpa!",
        "DIM Web is ready" => "DIM Web siap",
        "Opened in your browser" => "Dibuka di browser",
        "Open the sign-in link below" => "Buka tautan masuk di bawah",
        "Web" => "Web",
        "Sign-in link:" => "Tautan masuk:",
        "Resume" => "Lanjutkan",
        "Press Ctrl+C to stop the Web workspace." => "Ctrl+C untuk menghentikan workspace Web.",
        "Feedback or ideas? Join us on Discord:" => {
            "Ada masukan atau ide? Bergabunglah dengan kami di Discord:"
        }
        "To resume this session:" => "Lanjutkan sesi ini:",

        "start a new session" => "mulai sesi baru",
        "show or set the reasoning effort" => "lihat/atur tingkat penalaran",
        "show or set the priority service tier (on|off)" => {
            "lihat/atur tier layanan prioritas (on|off)"
        }
        "list agents or switch this session's agent" => "daftar agen atau ganti agen sesi",
        "list MCP servers, sign in or out (login|logout ID)" => {
            "daftar server MCP, masuk/keluar (login|logout ID)"
        }
        "resume a previous session" => "lanjutkan sesi sebelumnya",
        "turn the web interface on or off" => "aktifkan atau nonaktifkan antarmuka web",
        "show the context window usage" => "lihat pemakaian jendela konteks",
        "interrupt the run" => "interupsi run",
        "steer with the next queued message" => "steer dengan pesan antrean berikutnya",
        "scroll to the top" => "gulir ke atas",
        "scroll to the bottom" => "gulir ke bawah",
        "pick an earlier message to edit or quote" => "pilih pesan lama untuk diedit/dikutip",
        "cycle tool details and compaction summaries" => {
            "ganti tampilan detail tool dan ringkasan pemadatan"
        }
        "switch between fullscreen and scrollback" => "ganti layar penuh/scrollback",
        "switch theme" => "ganti tema",
        "switch language" => "ganti bahasa",
        "select a model" => "pilih model",
        "connect a provider" => "hubungkan provider",
        "sign in to DimAgent" => "masuk ke DimAgent",
        "DimAgent account · usage · sign out" => "akun DimAgent · pemakaian · keluar",
        "configure tool approvals" => "atur persetujuan tool",
        "choose ask or full access" => "pilih tanya atau akses penuh",
        "open settings" => "buka pengaturan",
        "exit" => "keluar",

        "Default for new sessions in {folder}: {model}" => {
            "Model default untuk sesi baru di {folder}: {model}"
        }
        "Default for new sessions: {model}" => "Model default untuk sesi baru: {model}",
        "Enter select · Esc clear/close" => "Enter pilih · Esc hapus/tutup",
        "esc close" => "esc tutup",
        "Suggestions" => "Saran",
        "Skills" => "Skill",
        "Skill loaded: {name}" => "Skill dimuat: {name}",
        "Hook context · {count} line" => "Konteks hook · {count} baris",
        "Hook context · {count} lines" => "Konteks hook · {count} baris",
        "Stop hook follow-up · {count} line" => "Tindak lanjut hook Stop · {count} baris",
        "Stop hook follow-up · {count} lines" => "Tindak lanjut hook Stop · {count} baris",
        "Commands" => "Perintah",
        "Command Palette" => "Palet Perintah",
        "No matches" => "Tak ada hasil",

        "[Text: {preview} ({count} chars)]" => "[Teks: {preview} ({count} karakter)]",
        "[... {count} lines]" => "[… {count} baris]",
        "pasted text" => "teks tempelan",

        "on" => "aktif",
        "off" => "nonaktif",
        "Interface" => "Antarmuka",
        "Theme" => "Tema",
        "Language" => "Bahasa",
        "Startup UI form" => "Bentuk UI awal",
        "Default send mode" => "Mode pengiriman bawaan",
        "fullscreen" => "layar penuh",
        "scrollback" => "scrollback",
        "Tool details" => "Detail tool",
        "Thinking details" => "Detail pemikiran",
        "expanded" => "terbuka",
        "collapsed" => "terlipat",
        "Mouse" => "Mouse",
        "Permissions" => "Izin",
        "Tool approvals" => "Persetujuan tool",
        "Execution" => "Eksekusi",
        "Models" => "Model",
        "Settings" => "Pengaturan",
        "↑↓ move · Enter select · ←→/Space change · Esc close" => {
            "↑↓ pindah · Enter pilih · ←→/Space ubah · Esc tutup"
        }

        "↑↓ preview · Enter save · Esc restore" => {
            "↑↓ pratinjau · Enter simpan · Esc pulihkan"
        }
        "System default ({locale})" => "Bawaan sistem ({locale})",

        "↑↓ preview · Enter apply · Esc cancel" => {
            "↑↓ pratinjau · Enter terapkan · Esc batal"
        }
        "System" => "Sistem",
        "Could not save the theme: {error}" => "Tidak bisa menyimpan tema: {error}",

        "Sessions" => "Sesi",
        "Recent sessions unavailable: {error}" => "Sesi terbaru tidak tersedia: {error}",
        "An attachment is still being prepared; wait or cancel it before switching computers." => {
            "Lampiran masih disiapkan; tunggu atau batalkan sebelum berganti komputer."
        }
        "Two drafts are still here; clear one before opening the command palette." => {
            "Masih ada dua draf; hapus salah satunya sebelum membuka palet perintah."
        }
        "Sessions · This workspace" => "Sesi · Workspace ini",
        "Sessions · This repository" => "Sesi · Repositori ini",
        "Sessions · All workspaces" => "Sesi · Semua workspace",
        "No saved sessions in this workspace. Ctrl+S shows more." => {
            "Belum ada sesi tersimpan di workspace ini. Ctrl+S menampilkan lebih banyak."
        }
        "Enter open · Ctrl+X delete · Ctrl+S scope · Ctrl+R refresh · Esc close" => {
            "Enter buka · Ctrl+X hapus · Ctrl+S cakupan · Ctrl+R refresh · Esc tutup"
        }
        "Loading sessions..." => "Memuat sesi…",
        "No saved sessions yet." => "Belum ada sesi tersimpan.",
        "No matching sessions." => "Tak ada sesi cocok.",
        "now" => "baru saja",
        "{count}m ago" => "{count}mnt lalu",
        "{count}h ago" => "{count}j lalu",
        "{count}d ago" => "{count}hr lalu",

        "Select a model" => "Pilih model",
        "Loading models..." => "Memuat model…",
        "No models available. Connect a provider first." => {
            "Tak ada model. Hubungkan provider dulu."
        }
        "No matching models." => "Tak ada model cocok.",
        "current" => "saat ini",
        "Edit models" => "Edit model",
        "{provider}: 1 model unavailable · dimcode models {id}" => {
            "{provider}: 1 model tak tersedia · dimcode models {id}"
        }
        "{provider}: {count} models unavailable · dimcode models {id}" => {
            "{provider}: {count} model tak tersedia · dimcode models {id}"
        }
        "{provider}: 1 model needs a window · dimcode models {id} --set-missing-limits" => {
            "{provider}: 1 model membutuhkan jendela · dimcode models {id} --set-missing-limits"
        }
        "{provider}: {count} models need a window · dimcode models {id} --set-missing-limits" => {
            "{provider}: {count} model membutuhkan jendela · dimcode models {id} --set-missing-limits"
        }
        "{provider}: no models · dimcode models {id} --refresh" => {
            "{provider}: tanpa model · dimcode models {id} --refresh"
        }
        "{provider}: no models · add a model with provider.models.create" => {
            "{provider}: tanpa model · tambahkan model dengan provider.models.create"
        }
        "{provider}: {unavailable} unavailable and {disabled} disabled · dimcode models {id}" => {
            "{provider}: {unavailable} tidak tersedia dan {disabled} dinonaktifkan · dimcode models {id}"
        }
        "{provider}: catalog unreadable · dimcode models {id}" => {
            "{provider}: katalog tidak terbaca · dimcode models {id}"
        }
        "A model whose limits are undeclared cannot be selected; declare them with dimcode models {id} --set-missing-limits --context-window N --max-output-tokens N." => {
            "Model yang batasnya belum dideklarasikan tidak dapat dipilih; deklarasikan dengan dimcode models {id} --set-missing-limits --context-window N --max-output-tokens N."
        }
        "Declare them with dimcode models {provider} --set-limits {model} --context-window N --max-output-tokens N." => {
            "Deklarasikan dengan dimcode models {provider} --set-limits {model} --context-window N --max-output-tokens N."
        }
        "No cached catalog. Sign in and run models PROVIDER --refresh." => {
            "Tidak ada katalog tersimpan. Masuk dan jalankan models PROVIDER --refresh."
        }
        "Saved model preferences cleared" => "Preferensi model tersimpan dihapus",
        "{provider}: 1 model disabled · dimcode models {id}" => {
            "{provider}: 1 model dinonaktifkan · dimcode models {id}"
        }
        "{provider}: {count} models disabled · dimcode models {id}" => {
            "{provider}: {count} model dinonaktifkan · dimcode models {id}"
        }
        "No models. Run dimcode models {id} --refresh to list them." => {
            "Tidak ada model. Jalankan dimcode models {id} --refresh untuk menampilkannya."
        }
        "No models. The provider listed none." => {
            "Tidak ada model. Penyedia tidak menampilkan satu pun."
        }
        "Enter select · Esc back" => "Enter pilih · Esc kembali",
        "Subagent models" => "Model subagen",
        "Subagent models: {policy}" => "Model subagen: {policy}",
        "Fixed subagent model" => "Model subagen tetap",
        "Agent choice (default)" => "Pilihan agen (bawaan)",
        "Agent choice" => "Pilihan agen",
        "Inherit requesting branch" => "Warisi cabang peminta",
        "Fixed model" => "Model tetap",
        "Applies to new members, including named Agents." => {
            "Untuk anggota baru, termasuk Agen bernama."
        }
        "Existing members keep their models." => "Anggota lama tetap pakai modelnya.",
        "Conversation model" => "Model percakapan",
        "Selected: {model}" => "Dipilih: {model}",
        "Model management" => "Manajemen model",
        "Manage models" => "Kelola model",
        "1 provider" => "1 penyedia",
        "{count} providers" => "{count} penyedia",
        "ready" => "siap",
        "no models" => "tanpa model",
        "catalog unreadable" => "catalog tak terbaca",
        "{count} with missing limits" => "{count} tanpa batas",
        "{count} unavailable" => "{count} tidak tersedia",
        "{count} disabled" => "{count} nonaktif",
        "{count} without models" => "{count} tanpa model",
        "{count} unreadable" => "{count} tak terbaca",
        "{unavailable} unavailable, {disabled} disabled" => {
            "{unavailable} tidak tersedia, {disabled} nonaktif"
        }
        "Enter select + default · ←/→ effort · Tab section · Esc clear/close" => {
            "Enter pilih + default · ←/→ upaya · Tab bagian · Esc hapus/tutup"
        }
        "Enter change · Tab section · Esc clear/close" => {
            "Enter ubah · Tab bagian · Esc hapus/tutup"
        }
        "Enter manage · Tab section · Esc clear/close" => {
            "Enter kelola · Tab bagian · Esc hapus/tutup"
        }
        "Enter manage · Esc back" => "Enter kelola · Esc kembali",
        "unknown" => "tak diketahui",
        "Subagent model policy saved" => "Kebijakan model subagen disimpan",
        "Subagent model policy changed elsewhere; choose again to reread it" => {
            "Kebijakan model subagen diubah di tempat lain; pilih lagi untuk muat ulang"
        }
        "Subagent model policy: {error}" => "Kebijakan model subagen: {error}",
        "drawing diagram… {count} lines" => "menggambar diagram… {count} baris",
        "Task complete" => "Tugas selesai",
        "Background task finished: {label}" => "Tugas latar selesai: {label}",
        "Background task failed: {label}" => "Tugas latar gagal: {label}",
        "Background task stopped: {label}" => "Tugas latar dihentikan: {label}",
        "Background tasks" => "Tugas latar",
        "Nothing runs in the background." => "Tidak ada yang berjalan di latar.",
        "No matching tasks." => "Tidak ada tugas yang cocok.",
        "Permission needed: {tool}" => "Perlu izin: {tool}",
        "Question waiting for your answer" => "Pertanyaan menunggu jawaban",
        "Notify when agent needs you" => "Beri tahu saat agen butuh Anda",
        "Show ACP sessions" => "Tampilkan sesi ACP",
        "Prompt suggestion" => "Saran prompt",
        "Prompt suggestion: {error}" => "Saran prompt: {error}",
        "Suggestions are paused in this session because offers went unused. Turn them off and on in /settings to resume." => {
            "Saran dijeda di sesi ini karena ada tawaran yang tidak dipakai. Matikan lalu nyalakan lagi di /settings untuk melanjutkan."
        }
        "show the key bindings" => "lihat pintasan tombol",
        "check for a newer version" => "periksa versi yang lebih baru",
        "Application keys" => "Tombol aplikasi",
        "Enter submit when idle · Shift+Enter / Alt+Enter / Ctrl+J newline · ↑↓ history" => {
            "Enter kirim saat idle · Shift+Enter / Alt+Enter / Ctrl+J baris baru · ↑↓ riwayat"
        }
        "Running with a draft: Enter {default} · Ctrl+S {alternate}" => {
            "Sedang berjalan dengan draf: Enter {default} · Ctrl+S {alternate}"
        }
        "Empty draft: {keys} steer first queued" => {
            "Draf kosong: {keys} mengirim antrean pertama ke proses yang sedang berjalan"
        }
        "Ctrl+P commands · Ctrl+O expand or collapse tools and thinking · Esc interrupt, queued messages return · Shift+← edit last queued" => {
            "Ctrl+P perintah · Ctrl+O bentangkan atau lipat alat dan pemikiran · Esc interupsi, pesan antrean kembali · Shift+← edit antrean terakhir"
        }
        "Reading file" => "Membaca file",
        "Searching" => "Mencari",
        "Editing file" => "Mengedit file",
        "Running command" => "Menjalankan perintah",
        "Running tool" => "Menjalankan alat",
        "Ctrl+Enter interrupt and send now: the draft and every held message, as one message" => {
            "Ctrl+Enter hentikan dan kirim sekarang: draf dan semua pesan tertahan sebagai satu pesan"
        }
        "Send now failed: {error}; the draft was kept" => {
            "Kirim sekarang gagal: {error}; draf dipertahankan"
        }
        "Send now failed: {error}" => "Kirim sekarang gagal: {error}",
        "Send now cancelled; the draft was kept" => "Kirim sekarang dibatalkan; draf dipertahankan",
        "Send now is still stopping the run; the draft was kept" => {
            "Kirim sekarang masih menghentikan proses; draf dipertahankan"
        }
        "Send now is stopping the run; paste again when the draft is sent" => {
            "Kirim sekarang sedang menghentikan proses; tempel lagi setelah draf terkirim"
        }
        "Send now is waiting for the insertion before sending" => {
            "Kirim sekarang menunggu penyisipan sebelum mengirim"
        }
        "Ctrl+C clear, twice to exit · Ctrl+D exit on an empty draft" => {
            "Ctrl+C hapus, 2x untuk keluar · Ctrl+D keluar jika draf kosong"
        }
        "Shift+Tab cycle permissions (composer focused)" => {
            "Shift+Tab ganti izin (saat kolom masukan aktif)"
        }
        "Shift+Tab newer target while picked · Esc return to composer" => {
            "Saat dipilih, Shift+Tab ke target lebih baru · Esc kembali ke masukan"
        }
        "Permission unavailable" => "Izin tidak tersedia",
        "Fullscreen" => "Layar penuh",
        "PageUp/PageDown scroll · Home/End top or bottom (empty draft) · Tab pick a message, e edit it, q quote it" => {
            "PageUp/PageDown gulir · Home/End atas/bawah (saat draf kosong) · Tab pilih pesan, e edit, q kutip"
        }
        "wheel scroll · drag select and copy · click a link to open it, a tool group to expand it" => {
            "roda gulir · seret pilih dan salin · klik tautan/grup tool untuk membukanya"
        }
        "mouse off (/settings): the terminal selects and copies" => {
            "mouse nonaktif (/settings): terminal yang pilih dan salin"
        }
        "Terminal-owned history" => "Riwayat milik terminal",
        "scroll: {value}" => "gulir: {value}",
        "search: {value}" => "cari: {value}",
        "copy: {value}" => "salin: {value}",
        "terminal search" => "cari di terminal",
        "terminal scrollback" => "scrollback terminal",
        "terminal copy" => "salin terminal",
        "drag to select" => "seret untuk pilih",
        "drag or {shortcut}" => "seret atau {shortcut}",
        "Compacting context…" => "Mengompresi konteks…",
        "Context compacted" => "Konteks dikompresi",
        "Context compaction skipped" => "Kompresi konteks dilewati",
        "Context compaction failed" => "Kompresi konteks gagal",
        "Context compaction cancelled" => "Kompresi konteks dibatalkan",
        "Context" => "Konteks",
        "Context unavailable until the model answers" => {
            "Konteks belum tersedia hingga model menjawab"
        }
        "Context available after the next model request" => {
            "Konteks tersedia setelah permintaan berikutnya ke model"
        }
        "Context usage unavailable" => "Penggunaan konteks tidak tersedia",
        "near the compaction threshold" => "mendekati ambang kompresi",
        "This daemon does not support context compaction" => {
            "Daemon ini tidak mendukung kompresi konteks"
        }
        "compact the context of the shown line" => "kompresi konteks baris yang ditampilkan",
        "follow or change the shown line's goal" => "ikuti atau ubah goal baris yang ditampilkan",
        "◎ goal active" => "◎ goal aktif",
        "◎ goal paused" => "◎ goal dijeda",
        "Context compacted without a new model summary" => {
            "Konteks dipadatkan tanpa ringkasan baru dari model"
        }
        "missing sections: {parts}" => "bagian yang hilang: {parts}",
        "insufficient space: {parts}" => "ruang tidak cukup: {parts}",
        "system prompt" => "system prompt",
        "tools" => "alat",
        "appended messages" => "pesan tambahan",
        "keyed baseline" => "baseline ber-kunci",
        "pinned inputs" => "input yang dipatok",
        "digest" => "digest",
        "summary" => "ringkasan",
        "The first message was not sent; your new draft was kept." => {
            "Pesan pertama tidak terkirim; draf baru Anda dipertahankan."
        }
        "The App Server is still {server} because other clients are using it; this {client} client uses it too. Run `dimcode daemon stop` when they are done, and the next start runs {client}." => {
            "App Server masih {server} karena klien lain sedang memakainya; klien {client} ini juga memakainya. Jalankan `dimcode daemon stop` setelah mereka selesai; mulai berikutnya akan menjalankan {client}."
        }
        "The App Server is still {server} because other clients are using it, and it speaks protocol v{protocol}, which this {client} client cannot use. No Session was started. Run `dimcode daemon stop` when they are done, and the next start runs {client}." => {
            "App Server masih {server} karena klien lain sedang memakainya, dan ia memakai protokol v{protocol}, yang tidak dapat dipakai klien {client} ini. Tidak ada sesi yang dimulai. Jalankan `dimcode daemon stop` setelah mereka selesai; mulai berikutnya akan menjalankan {client}."
        }
        "The App Server is still {server} because other clients are using it (connections: {connections}, attached Sessions: {attached}, running turns: {running}), and it speaks protocol v{protocol}, which this {client} client cannot use. No Session was started. Run `dimcode daemon stop` when they are done, and the next start runs {client}." => {
            "App Server masih {server} karena klien lain sedang memakainya (koneksi: {connections}, sesi terlampir: {attached}, giliran berjalan: {running}), dan ia memakai protokol v{protocol}, yang tidak dapat dipakai klien {client} ini. Tidak ada sesi yang dimulai. Jalankan `dimcode daemon stop` setelah mereka selesai; mulai berikutnya akan menjalankan {client}."
        }
        "The App Server is still {server} because other clients are using it (connections: {connections}, attached Sessions: {attached}, running turns: {running}); this {client} client uses it too. Run `dimcode daemon stop` when they are done, and the next start runs {client}." => {
            "App Server masih {server} karena klien lain sedang memakainya (koneksi: {connections}, sesi terlampir: {attached}, giliran berjalan: {running}); klien {client} ini juga memakainya. Jalankan `dimcode daemon stop` setelah mereka selesai; mulai berikutnya akan menjalankan {client}."
        }
        "The App Server is still using a different build of {server}. Some features may be unavailable. After active work finishes, exit this client, run `{command}`, then reopen it." => {
            "App Server masih memakai build lain dari {server}. Sebagian fitur mungkin tidak tersedia. Setelah pekerjaan yang berjalan selesai, keluar dari klien ini, jalankan `{command}`, lalu buka lagi."
        }
        "The App Server's build could not be verified as this client's. If features are missing after an update, wait for active work to finish, exit this client, run `{command}`, then reopen it." => {
            "Build App Server tidak dapat dipastikan sama dengan klien ini. Jika fitur hilang setelah pembaruan, tunggu pekerjaan yang berjalan selesai, keluar dari klien ini, jalankan `{command}`, lalu buka lagi."
        }
        "Upgrading the local store from format v{from} to v{to}; this can take a while on a large store." => {
            "Memutakhirkan penyimpanan lokal dari format v{from} ke v{to}; ini bisa memakan waktu pada penyimpanan besar."
        }
        "Upgrading the local store · {seconds} s · {stage}" => {
            "Memutakhirkan penyimpanan lokal · {seconds} dtk · {stage}"
        }
        "moving retained images into Session files" => {
            "memindahkan gambar yang disimpan ke berkas sesi"
        }
        "updating the text index of the rows that changed" => {
            "memperbarui indeks teks baris yang berubah"
        }
        "checking and committing the upgraded store" => {
            "memeriksa dan menyimpan penyimpanan yang dimutakhirkan"
        }
        "A prompt save is still in progress" => "Penyimpanan prompt masih berjalan",
        "Base prompt" => "Prompt dasar",
        "Before/after comparison is unavailable for this record." => {
            "Perbandingan sebelum/sesudah tidak tersedia untuk catatan ini."
        }
        "Cancelling generation…" => "Membatalkan pembuatan…",
        "Changes" => "Perubahan",
        "Compaction prompt" => "Prompt pemadatan",
        "Could not open the share destination" => "Gagal membuka tujuan berbagi",
        "Could not save ZIP" => "Gagal menyimpan ZIP",
        "Default: current-session diagnostics only." => "Bawaan: hanya diagnostik sesi saat ini.",
        "Draft a GitHub issue" => "Buat draf issue GitHub",
        "Email the ZIP to {email}" => "Kirim ZIP ke {email} lewat email",
        "Enter apply · Esc back" => "Enter terapkan · Esc kembali",
        "This report contains error diagnostics only; session text is unavailable." => {
            "Laporan ini hanya berisi diagnostik error; teks sesi tidak tersedia."
        }
        "Esc back · x stop agent · ↑↓ PgUp PgDn scroll · Home/End jump" => {
            "Esc kembali · x hentikan agen · ↑↓ PgUp PgDn gulir · Home/End lompat"
        }
        "Esc back · ↑↓ PgUp PgDn scroll · Home/End jump" => {
            "Esc kembali · ↑↓ PgUp PgDn gulir · Home/End lompat"
        }
        "[x] Include chat context (redacted)" => "[x] Sertakan konteks obrolan (disamarkan)",
        "[x] Include chat context (not redacted)" => {
            "[x] Sertakan konteks obrolan (tidak disamarkan)"
        }
        "[ ] Include chat context" => "[ ] Sertakan konteks obrolan",
        "[x] Omit recent activity" => "[x] Tanpa aktivitas terbaru",
        "[ ] Omit recent activity" => "[ ] Tanpa aktivitas terbaru",
        "[x] Omit error codes" => "[x] Tanpa kode galat",
        "[ ] Omit error codes" => "[ ] Tanpa kode galat",
        "[x] Omit correlation IDs" => "[x] Tanpa ID korelasi",
        "[ ] Omit correlation IDs" => "[ ] Tanpa ID korelasi",
        "Save report ZIP locally" => "Simpan ZIP lokal",
        "Includes app version, system info, and session diagnostics; recent activity is included when available." => {
            "Berisi versi aplikasi, info sistem, diagnostik sesi, dan aktivitas terbaru jika tersedia."
        }
        "Includes app version, system info, provider errors, and recent activity when available. No chat text." => {
            "Berisi versi aplikasi, info sistem, detail galat penyedia, dan aktivitas terbaru jika tersedia. Tanpa teks obrolan."
        }
        "No chat text is included; without it the team may be unable to debug the bug." => {
            "Tidak ada teks obrolan; tanpanya tim mungkin tidak bisa menganalisis galatnya."
        }
        "Built on your computer. Nothing is sent until you choose to share it." => {
            "Dibuat di komputer Anda. Tidak ada yang dikirim sampai Anda membagikannya."
        }
        "Includes recent chat messages. Obvious secrets are removed; review before sharing." => {
            "Berisi pesan obrolan terbaru. Rahasia yang jelas disamarkan; periksa sebelum membagikan."
        }
        "Includes recent chat messages. Common credentials are still removed; other sensitive text stays. Review before sharing." => {
            "Berisi pesan obrolan terbaru. Kredensial umum tetap dihapus; teks sensitif lainnya tetap ada. Periksa sebelum membagikan."
        }
        "Review the preview before sharing: chat messages may contain sensitive information." => {
            "Periksa pratinjau sebelum membagikan: obrolan mungkin berisi informasi sensitif."
        }
        "Recent activity · no records to include" => {
            "Aktivitas terbaru · tidak ada catatan untuk disertakan"
        }
        "Recent activity · included in the diagnostics" => {
            "Aktivitas terbaru · disertakan dalam diagnostik"
        }
        "Recent activity · not included in the report" => {
            "Aktivitas terbaru · tidak disertakan dalam laporan"
        }
        "Recent activity · could not be read" => "Aktivitas terbaru · tidak dapat dibaca",
        "Recent activity · unavailable" => "Aktivitas terbaru · tidak tersedia",
        "Recent activity · no records; only the error is included" => {
            "Aktivitas terbaru · tidak ada catatan; hanya error yang disertakan"
        }
        "Generate report" => "Buat laporan",
        "Nothing is uploaded. The ZIP stays on this computer until you share it." => {
            "Tidak ada yang diunggah. ZIP tetap di komputer ini sampai kamu membagikannya."
        }
        "Generating report…" => "Membuat laporan…",
        "Give feedback on Discord" => "Beri masukan di Discord",
        "Input" => "Masukan",
        "Invalid report ZIP" => "ZIP laporan tidak valid",
        "Local generation does not call a model." => "Pembuatan lokal tidak memanggil model.",
        "Model · Generate locally" => "Model · Buat secara lokal",
        "New" => "Baru",
        "No content changes." => "Tidak ada perubahan isi.",
        "No session to report." => "Tidak ada sesi untuk dilaporkan.",
        "Old" => "Lama",
        "Opened Discord" => "Discord dibuka",
        "Opened GitHub issue draft" => "Draf issue GitHub dibuka",
        "Options" => "Opsi",
        "Prepare report again" => "Siapkan laporan lagi",
        "Preparing report…" => "Menyiapkan laporan…",
        "Prompt saved; applies to new Sessions" => "Prompt disimpan; berlaku untuk Sesi baru",
        "Prompt settings are not available" => "Pengaturan prompt tidak tersedia",
        "Prompts" => "Prompt",
        "Read-only: this agent has finished." => "Hanya baca: agen ini sudah selesai.",
        "Read-only: you can watch this agent or stop it." => {
            "Hanya baca: Anda bisa memantau agen ini atau menghentikannya."
        }
        "[x] Redact" => "[x] Samarkan",
        "[ ] Redact" => "[ ] Samarkan",
        "Redact is off. The ZIP may contain sensitive text from recent messages." => {
            "Penyamaran nonaktif. ZIP bisa memuat teks sensitif dari pesan terbaru."
        }
        "Refresh report plan" => "Segarkan rencana laporan",
        "Report ready" => "Laporan siap",
        "Create an error report" => "Buat laporan error",
        "More options…" => "Opsi lainnya…",
        "Collapse extra options" => "Tutup opsi lainnya",
        "[x] Sensitive values are redacted (off = keep originals for evaluation)" => {
            "[x] Nilai sensitif telah disamarkan (matikan untuk menyimpan original demi evaluasi)"
        }
        "[ ] Not redacted — originals kept for evaluation" => {
            "[ ] Tidak disamarkan — original disimpan untuk evaluasi"
        }
        "Save ZIP + email draft" => "Simpan ZIP + draf email",
        "Sensitive values are automatically redacted; the report is built on your computer and nothing is sent until you choose to share it." => {
            "Nilai sensitif otomatis disamarkan; laporan dibuat di komputer Anda dan tidak ada yang dikirim sampai Anda membagikannya."
        }
        "The email draft is for investigating this issue only." => {
            "Draf email hanya untuk menganalisis masalah ini."
        }
        "Redaction is off — originals are kept for evaluation; nothing is sent until you choose to share it." => {
            "Penyamaran mati — original disimpan untuk evaluasi; tidak ada yang dikirim sampai Anda membagikannya."
        }
        "Create a session report" => "Buat laporan sesi",
        "Resetting {field}; the old text is kept in {path}" => {
            "Mengatur ulang {field}; teks lama disimpan di {path}"
        }
        "Result" => "Hasil",
        "Run /report to create a report." => "Jalankan /report untuk membuat laporan.",
        "Running…" => "Berjalan…",
        "Save ZIP" => "Simpan ZIP",
        "Saved ZIP" => "ZIP tersimpan",
        "Only diagnostics are included. No chat text." => {
            "Hanya diagnostik yang disertakan. Tanpa teks percakapan."
        }
        "This report has no chat text." => "Laporan ini tidak berisi teks percakapan.",
        "Conversation included; redaction does not remove all sensitive text." => {
            "Percakapan disertakan; penyamaran tidak menghapus semua teks sensitif."
        }
        "Conversation included without redaction." => "Percakapan disertakan tanpa penyamaran.",
        "Conversation requested; check the updated preview." => {
            "Percakapan diminta; periksa pratinjau yang diperbarui."
        }
        "Report plan included conversation without permission." => {
            "Rencana laporan menyertakan percakapan tanpa izin."
        }
        "[ ] Include conversation" => "[ ] Sertakan percakapan",
        "[x] Include conversation" => "[x] Sertakan percakapan",
        "Review the ZIP before sharing; it may contain sensitive text." => {
            "Periksa ZIP sebelum membagikannya; file ini mungkin berisi teks sensitif."
        }
        "Preview ZIP files" => "Pratinjau file ZIP",
        "Preview pending" => "Pratinjau tertunda",
        "Preview unavailable" => "Pratinjau tidak tersedia",
        "↑↓/PgUp/PgDn scroll · Esc back" => "↑↓/PgUp/PgDn gulir · Esc kembali",
        "PgUp/PgDn details · ↑↓ move · Enter select · Esc close" => {
            "PgUp/PgDn detail · ↑↓ pindah · Enter pilih · Esc tutup"
        }
        "PgUp/PgDn details · ↑↓ move · Enter/Space select · Esc close" => {
            "PgUp/PgDn detail · ↑↓ pindah · Enter/Spasi pilih · Esc tutup"
        }
        "No plan preview was generated; the email draft needs a matching preview." => {
            "Tidak ada pratinjau rencana untuk dicocokkan; draf email butuh pratinjau yang cocok."
        }
        "Generated files differ from the plan preview. Email is unavailable." => {
            "File yang dihasilkan berbeda dari pratinjau rencana. Email tidak tersedia."
        }
        "Email unavailable without matching plan and ZIP previews." => {
            "Email tidak tersedia tanpa pratinjau rencana dan ZIP yang cocok."
        }
        "Preview report files" => "Pratinjau file laporan",
        "Email is for investigating this report only, not regression testing." => {
            "Email hanya untuk menyelidiki laporan ini, bukan pengujian regresi."
        }
        "Open email draft" => "Buka draf email",
        "Email details" => "Detail email",
        "To: {email}" => "Kepada: {email}",
        "Subject: {subject}" => "Subjek: {subject}",
        "Attach the saved ZIP manually. If no draft opens, use these details. Nothing was sent." => {
            "Lampirkan ZIP yang tersimpan secara manual. Jika draf tidak terbuka, gunakan detail ini. Tidak ada yang dikirim."
        }
        "Could not launch email. Compose manually and attach the saved ZIP." => {
            "Tidak dapat membuka email. Tulis pesan secara manual dan lampirkan ZIP yang tersimpan."
        }
        "Compose manually and attach the saved ZIP. Nothing was sent." => {
            "Tulis pesan secara manual dan lampirkan ZIP yang tersimpan. Tidak ada yang dikirim."
        }
        "Saved ZIP missing, unreadable, or changed. Save a new copy." => {
            "ZIP yang tersimpan hilang, tidak dapat dibaca, atau berubah. Simpan salinan baru."
        }
        "Current model" => "Model saat ini",
        "Mail purpose · email text only; it does not change the ZIP" => {
            "Tujuan email · hanya teks email; tidak mengubah ZIP"
        }
        "Skills instructions" => "Instruksi skill",
        "Some options were unsupported." => "Sebagian opsi tidak didukung.",
        "Tab also picks tool headers · Enter/Space toggle the focused tool" => {
            "Tab juga memilih judul tool · Enter/Spasi membuka atau menutup tool yang difokuskan"
        }
        "This session is closed and cannot be resumed. Read its stored history with dimcode export {id} using the same --home." => {
            "Sesi ini sudah ditutup dan tidak bisa dilanjutkan. Baca riwayat tersimpannya dengan dimcode export {id} memakai --home yang sama."
        }
        "Turn Redact off to attach recent user/assistant text to ZIP; it may contain sensitive data." => {
            "Matikan Samarkan agar teks pengguna dan asisten terbaru dilampirkan ke ZIP; isinya bisa memuat data sensitif."
        }
        "Updating report plan…" => "Memperbarui rencana laporan…",
        "Usage: /report" => "Penggunaan: /report",
        "Waiting for result…" => "Menunggu hasil…",
        "ZIP contents: report.md, diagnostics.json" => "Isi ZIP: report.md, diagnostics.json",
        "agent result" => "hasil agen",
        "built-in" => "bawaan",
        "custom" => "kustom",
        "create a local report for this session" => "buat laporan lokal untuk sesi ini",
        "skills replaces the marker and call shape; the skill tool and list stay · r reset" => {
            "skills mengganti penanda dan bentuk pemanggilan; tool skill dan daftarnya tetap · r atur ulang"
        }
        "… {count} unchanged lines" => "… {count} baris tidak berubah",
        "↑↓ move · Enter edit · r reset · Esc close" => {
            "↑↓ pindah · Enter ubah · r atur ulang · Esc tutup"
        }
        "↑↓ move · Enter select · ←→/Space change · r reset · Esc close" => {
            "↑↓ pindah · Enter pilih · ←→/Spasi ubah · r atur ulang · Esc tutup"
        }
        "↑↓/Tab move · Enter select · Esc close" => "↑↓/Tab pindah · Enter pilih · Esc tutup",
        "Permission mode" => "Mode izin",
        "Related settings" => "Pengaturan terkait",
        "open" => "buka",
        "User-wide command rules. Allow skips asks, never denials." => {
            "Aturan perintah untuk seluruh pengguna. Izinkan melewati pertanyaan, tidak pernah melewati penolakan."
        }
        "keep mode" => "pertahankan mode",
        "use mode" => "pakai mode",
        "Current session; remembered for new sessions. {consequence}" => {
            "Sesi saat ini saja; diingat untuk sesi baru. {consequence}"
        }
        "↑↓/Tab move · Enter {action} · Esc close" => {
            "↑↓/Tab pindah · Enter {action} · Esc tutup"
        }
        "Writes and commands denied; external reads may ask." => {
            "Penulisan dan perintah ditolak; pembacaan eksternal bisa meminta izin."
        }
        "Files and commands run without prompts. Explicit denies remain." => {
            "Berkas dan perintah berjalan tanpa konfirmasi. Penolakan eksplisit tetap berlaku."
        }
        "↑↓ move · Enter select · Esc close" => "↑↓ pindah · Enter pilih · Esc tutup",
        "Sandbox is unavailable on this host: {reason}" => {
            "Sandbox tidak tersedia di host ini: {reason}"
        }
        "Off" => "Mati",
        "selected" => "dipilih",
        "Save" => "Simpan",
        "Reset to defaults" => "Atur ulang ke bawaan",
        "Reload" => "Muat ulang",
        "Discard edits and read the current settings" => {
            "Buang perubahan dan baca pengaturan saat ini"
        }
        "Yes (y)" => "Ya (y)",
        "Cancel (n)" => "Batal (n)",
        "y confirm · Enter/Esc cancel" => "y konfirmasi · Enter/Esc batal",
        "On" => "Nyala",
        "Sandbox" => "Sandbox",
        "Network access" => "Akses jaringan",
        "switch" => "ubah",
        "Sandbox off" => "Sandbox mati",
        "No network" => "Tanpa jaringan",
        "Not used in Full access" => "Tidak berlaku pada Akses penuh",
        "Not used while the sandbox is off" => "Tidak berlaku saat sandbox mati",
        "Command sandbox" => "Sandbox perintah",
        "Command sandbox · all sessions on this computer" => {
            "Sandbox perintah · semua sesi di komputer ini"
        }
        "Command sandbox · all sessions on {computer}" => {
            "Sandbox perintah · semua sesi di {computer}"
        }
        "Confines commands in Workspace write and Auto review. Applies to new commands." => {
            "Membatasi perintah dalam mode tulis ruang kerja dan tinjauan otomatis. Berlaku untuk perintah baru."
        }
        "Network access for sandboxed commands. Applies to new commands." => {
            "Akses jaringan untuk perintah di dalam sandbox. Berlaku untuk perintah baru."
        }
        "The connected server is too old for Auto review. Update Dim there to use it." => {
            "Server yang terhubung terlalu lama untuk tinjauan otomatis. Perbarui Dim di komputer itu."
        }
        "Now: this server keeps commands inside its workspace in every mode." => {
            "Saat ini: server ini membatasi perintah di dalam ruang kerjanya pada semua mode."
        }
        "Confines commands in every mode on this server. Applies to new commands." => {
            "Membatasi perintah pada semua mode di server ini. Berlaku untuk perintah baru."
        }
        "Now: commands run without a sandbox, unless this server confines them to a workspace." => {
            "Saat ini: perintah berjalan tanpa sandbox, kecuali server ini membatasinya ke ruang kerja."
        }
        "Now: commands run without a sandbox." => "Saat ini: perintah berjalan tanpa sandbox.",
        "Now: commands run without a sandbox; only file tools stay in the workspace." => {
            "Saat ini: perintah berjalan tanpa sandbox; hanya alat berkas yang dibatasi ke ruang kerja."
        }
        "Now: commands write only the workspace and granted paths, cannot read credentials, and can use the network." => {
            "Saat ini: perintah hanya menulis ke ruang kerja dan jalur yang diizinkan, tidak dapat membaca kredensial, dan dapat memakai jaringan."
        }
        "Now: commands write only the workspace and granted paths, cannot read credentials, and have no network." => {
            "Saat ini: perintah hanya menulis ke ruang kerja dan jalur yang diizinkan, tidak dapat membaca kredensial, dan tanpa jaringan."
        }
        "Workspace and granted paths writable; other risks usually ask." => {
            "Ruang kerja dan jalur yang diizinkan dapat ditulis; risiko lain biasanya meminta konfirmasi."
        }
        "No sandbox" => "Tanpa sandbox",
        "Commands refused" => "Perintah ditolak",
        "Write-only sandbox" => "Sandbox tulis-saja",
        "On (write-only)" => "Aktif (tulis-saja)",
        "On (cannot turn off)" => "Aktif (tidak dapat dimatikan)",
        "Off (refuses commands)" => "Nonaktif (menolak perintah)",
        "keep on" => "tetap aktif",
        "Now: new commands are refused because this server requires strict isolation that this write-only sandbox does not support." => {
            "Sekarang: perintah baru ditolak karena server ini memerlukan isolasi ketat yang tidak didukung sandbox tulis-saja ini."
        }
        "Now: commands write only the workspace and granted paths and can use the network, but credential reads are not blocked on this host." => {
            "Sekarang: perintah hanya menulis ke ruang kerja dan jalur yang diizinkan serta dapat menggunakan jaringan, tetapi pembacaan kredensial tidak diblokir di host ini."
        }
        "Now: new commands are refused because this write-only sandbox cannot disable network access." => {
            "Sekarang: perintah baru ditolak karena sandbox tulis-saja ini tidak dapat menonaktifkan akses jaringan."
        }
        "Write-only confinement in Workspace write and Auto review (credential reads are not blocked). Applies to new commands." => {
            "Pembatasan tulis-saja di Tulis ruang kerja dan Tinjauan otomatis (pembacaan kredensial tidak diblokir). Berlaku untuk perintah baru."
        }
        "This write-only sandbox cannot disable network access; turning it off refuses commands. Turn it on to run commands." => {
            "Sandbox tulis-saja ini tidak dapat menonaktifkan akses jaringan; mematikannya menolak perintah. Aktifkan untuk menjalankan perintah."
        }
        "This write-only sandbox cannot disable network access; disabling it would refuse commands." => {
            "Sandbox tulis-saja ini tidak dapat menonaktifkan akses jaringan; mematikannya akan menolak perintah."
        }
        "Read only" => "Hanya baca",
        "Workspace write" => "Tulis ruang kerja",
        "Auto review" => "Tinjauan otomatis",
        "Auto-review model" => "Model tinjauan otomatis",
        "Choose the model used for Auto review." => {
            "Pilih model yang digunakan untuk tinjauan otomatis."
        }
        "Safe asks are auto-reviewed; risky actions escalate to you with a summary." => {
            "Permintaan aman ditinjau otomatis; tindakan berisiko diteruskan kepada Anda beserta ringkasan."
        }
        "Loading auto-review settings…" => "Memuat pengaturan tinjauan otomatis…",
        "Follow session model" => "Ikuti model sesi",
        "Fast approval" => "Persetujuan cepat",
        "Optional decision model for faster approval checks." => {
            "Model keputusan opsional untuk pemeriksaan persetujuan lebih cepat."
        }
        "Auto-review model falls back to manual approval on error or timeout." => {
            "Kembali ke persetujuan manual jika terjadi kesalahan atau waktu habis."
        }
        "auto-approved" => "disetujui otomatis",
        "auto-denied" => "ditolak otomatis",
        "Agent" => "Agen",
        "agent" => "agen",
        "command" => "perintah",
        "ended" => "berakhir",
        "Signed in" => "Sudah masuk",
        "Retry" => "Coba lagi",
        "Provider changed; review the retained draft and press Apply again" => {
            "Provider berubah; periksa draf yang ditahan lalu tekan Terapkan lagi"
        }
        "y allow · a always · n reject · ←→/Tab move · Enter confirm" => {
            "y izinkan · a selalu · n tolak · ←→/Tab pindah · Enter konfirmasi"
        }
        "1 subagent" => "1 subagen",
        "{count} subagents" => "{count} subagen",
        "1 loop" => "1 perulangan",
        "{count} loops" => "{count} perulangan",
        "Loops unavailable" => "Perulangan tidak tersedia",
        "{field}: {error} Your text is kept in {path}" => {
            "{field}: {error} Teks Anda disimpan di {path}"
        }
        "{field}: {error}" => "{field}: {error}",
        "Prompts: {error}" => "Prompt: {error}",
        "Tools" => "Alat",
        "Tool mode" => "Mode alat",
        "Normal" => "Normal",
        "Code Mode" => "Mode kode",
        "Shell" => "Shell",
        "Paused" => "Dijeda",
        "Pausing" => "Menjeda",
        "Resuming" => "Melanjutkan",
        "Activities" => "Aktivitas",
        "Only the first page of activities is shown" => {
            "Hanya halaman pertama aktivitas yang ditampilkan"
        }
        "Final result" => "Hasil akhir",
        "The preview is cut; the run archive holds the whole result" => {
            "Pratinjau dipotong; arsip proses menyimpan hasil lengkap"
        }
        "No result yet" => "Belum ada hasil",
        "p pause · r resume · x stop workflow · Esc back" => {
            "p jeda · r lanjutkan · x hentikan alur kerja · Esc kembali"
        }
        "p pause · r resume · x stop workflow · Esc close" => {
            "p jeda · r lanjutkan · x hentikan alur kerja · Esc tutup"
        }
        "manage execution environments" => "kelola lingkungan eksekusi",
        "Environments" => "Lingkungan",
        "Enter default/attach · Ctrl+X detach · Ctrl+R refresh · Esc close" => {
            "Enter default/lampirkan · Ctrl+X lepas · Ctrl+R muat ulang · Esc tutup"
        }
        "Loading environments…" => "Memuat lingkungan…",
        "No environments available" => "Tidak ada lingkungan tersedia",
        "No matching environments" => "Tidak ada lingkungan yang cocok",
        "New E2B sandbox" => "Sandbox E2B baru",
        "Session environments" => "Lingkungan sesi",
        "Available environments" => "Lingkungan tersedia",
        _ => return None,
    })
}
