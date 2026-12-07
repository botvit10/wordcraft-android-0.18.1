package ai.storyteller.wordcraft

import android.app.Activity
import android.app.NativeActivity
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.CancellationSignal
import android.os.FileObserver
import android.os.ParcelFileDescriptor
import android.print.PageRange
import android.print.PrintAttributes
import android.print.PrintDocumentAdapter
import android.print.PrintDocumentInfo
import android.print.PrintManager
import android.provider.OpenableColumns
import android.text.InputType
import android.util.Log
import android.view.InputDevice
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.PointerIcon
import android.view.View
import android.view.ViewGroup
import android.view.WindowManager
import android.view.inputmethod.BaseInputConnection
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.ExtractedText
import android.view.inputmethod.ExtractedTextRequest
import android.view.inputmethod.InputConnection
import android.view.inputmethod.InputContentInfo
import androidx.core.content.FileProvider
import androidx.core.view.ViewCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import androidx.core.view.inputmethod.EditorInfoCompat
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.io.FileInputStream
import java.io.FileOutputStream
import java.io.IOException
import java.io.InputStream
import java.nio.file.Files
import java.nio.file.NoSuchFileException
import java.nio.file.StandardCopyOption
import java.nio.file.attribute.BasicFileAttributes
import java.nio.file.attribute.FileTime
import java.util.Locale
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong

class MainActivity : NativeActivity() {

    private data class PendingRequest(
        val id: Long,
        val kind: String,
        val purpose: String,
        val saveAs: Boolean,
        val fileName: String,
        val bytesPath: String?,
    )

    private data class ImeStateSnapshot(
        val text: String = "",
        val selStart: Int = 0,
        val selEnd: Int = 0,
    )

    private data class MirrorVersion(val modified: FileTime, val size: Long, val fileKey: Any?)

    private inner class ImeBridgeView(context: Context) : View(context) {
        private var composingChars = 0

        init {
            isFocusable = true
            isFocusableInTouchMode = true
        }

        override fun onCheckIsTextEditor(): Boolean = true

        override fun onTouchEvent(event: MotionEvent?): Boolean = false

        override fun onCreateInputConnection(outAttrs: EditorInfo): InputConnection {
            outAttrs.inputType = InputType.TYPE_CLASS_TEXT or
                InputType.TYPE_TEXT_FLAG_MULTI_LINE or
                InputType.TYPE_TEXT_FLAG_CAP_SENTENCES or
                InputType.TYPE_TEXT_FLAG_AUTO_CORRECT
            outAttrs.imeOptions = EditorInfo.IME_FLAG_NO_EXTRACT_UI or EditorInfo.IME_ACTION_NONE
            val snap = imeState
            outAttrs.initialSelStart = snap.selStart.coerceIn(0, snap.text.length)
            outAttrs.initialSelEnd = snap.selEnd.coerceIn(0, snap.text.length)
            EditorInfoCompat.setContentMimeTypes(
                outAttrs,
                arrayOf("image/png", "image/jpeg", "image/webp", "image/gif", "image/bmp", "image/*"),
            )
            return object : BaseInputConnection(this, true) {
                override fun getTextBeforeCursor(n: Int, flags: Int): CharSequence {
                    if (n <= 0) return ""
                    val s = imeState
                    val start = minOf(s.selStart, s.selEnd).coerceIn(0, s.text.length)
                    val from = (start - n).coerceAtLeast(0)
                    return s.text.substring(from, start)
                }

                override fun getTextAfterCursor(n: Int, flags: Int): CharSequence {
                    if (n <= 0) return ""
                    val s = imeState
                    val end = maxOf(s.selStart, s.selEnd).coerceIn(0, s.text.length)
                    val to = (end + n).coerceAtMost(s.text.length)
                    return s.text.substring(end, to)
                }

                override fun getSelectedText(flags: Int): CharSequence? {
                    val s = imeState
                    val lo = minOf(s.selStart, s.selEnd).coerceIn(0, s.text.length)
                    val hi = maxOf(s.selStart, s.selEnd).coerceIn(lo, s.text.length)
                    return if (lo < hi) s.text.substring(lo, hi) else null
                }

                override fun getExtractedText(request: ExtractedTextRequest?, flags: Int): ExtractedText {
                    val s = imeState
                    val lo = minOf(s.selStart, s.selEnd).coerceIn(0, s.text.length)
                    val hi = maxOf(s.selStart, s.selEnd).coerceIn(lo, s.text.length)
                    return ExtractedText().apply {
                        text = s.text
                        startOffset = 0
                        selectionStart = lo
                        selectionEnd = hi
                    }
                }

                override fun commitContent(
                    inputContentInfo: InputContentInfo,
                    flags: Int,
                    opts: Bundle?,
                ): Boolean {
                    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.N_MR1) return false
                    val grantPerm = (flags and InputConnection.INPUT_CONTENT_GRANT_READ_URI_PERMISSION) != 0
                    if (grantPerm) {
                        try {
                            inputContentInfo.requestPermission()
                        } catch (e: Exception) {
                            Log.w("WordCraftIme", "commitContent permission denied", e)
                            return false
                        }
                    }
                    try {
                        val uri = inputContentInfo.contentUri
                        val desc = inputContentInfo.description
                        val mime = if (desc.mimeTypeCount > 0) desc.getMimeType(0) else null
                        val seq = imeSeq.getAndIncrement()
                        val dst = File(ipcDir, "ime_img_${seq}.bin")
                        if (stageImageUriToFile(uri, mime, dst)) {
                            composingChars = 0
                            Log.i("WordCraftIme", "IC commitContent bytes=${dst.length()} mime=$mime")
                            queueImeEvent(JSONObject().put("imagePath", dst.absolutePath))
                            return true
                        }
                        dst.delete()
                    } catch (e: Exception) {
                        Log.w("WordCraftIme", "commitContent failed", e)
                    } finally {
                        if (grantPerm) {
                            try {
                                inputContentInfo.releasePermission()
                            } catch (_: Exception) {
                            }
                        }
                    }
                    return false
                }

                override fun setComposingText(text: CharSequence?, newCursorPosition: Int): Boolean {
                    val str = text?.toString() ?: ""
                    val del = composingChars
                    composingChars = str.codePointCount(0, str.length)
                    nativeQueueImeText(str, del)
                    return true
                }

                override fun commitText(text: CharSequence?, newCursorPosition: Int): Boolean {
                    val str = text?.toString() ?: ""
                    val del = composingChars
                    composingChars = 0
                    nativeQueueImeText(str, del)
                    return true
                }

                override fun finishComposingText(): Boolean {
                    composingChars = 0
                    return true
                }

                override fun deleteSurroundingText(beforeLength: Int, afterLength: Int): Boolean {
                    composingChars = 0
                    queueImeEvent(
                        JSONObject()
                            .put("delBefore", beforeLength.coerceAtLeast(0))
                            .put("delAfter", afterLength.coerceAtLeast(0))
                    )
                    return true
                }

                override fun sendKeyEvent(event: KeyEvent): Boolean {
                    if (handleCopyKeyEvent(event)) return true
                    if (handleNavOrModifiedKeyEvent(event, fromImeConnection = true)) {
                        composingChars = 0
                        return true
                    }
                    if (event.action == KeyEvent.ACTION_DOWN) {
                        when (event.keyCode) {
                            KeyEvent.KEYCODE_DEL -> {
                                composingChars = 0
                                queueImeEvent(JSONObject().put("delBefore", 1))
                                return true
                            }
                            KeyEvent.KEYCODE_FORWARD_DEL -> {
                                composingChars = 0
                                queueImeEvent(JSONObject().put("delAfter", 1))
                                return true
                            }
                            KeyEvent.KEYCODE_ENTER -> {
                                composingChars = 0
                                queueImeEvent(JSONObject().put("cmd", "enter"))
                                return true
                            }
                            KeyEvent.KEYCODE_TAB -> {
                                composingChars = 0
                                queueImeEvent(JSONObject().put("cmd", "tab"))
                                return true
                            }
                            KeyEvent.KEYCODE_PASTE -> {
                                composingChars = 0
                                syncClipboardFromAndroid()
                                queueImeEvent(JSONObject().put("cmd", "paste"))
                                return true
                            }
                            KeyEvent.KEYCODE_COPY -> {
                                queueImeEvent(JSONObject().put("cmd", "copy"))
                                return true
                            }
                            KeyEvent.KEYCODE_CUT -> {
                                composingChars = 0
                                queueImeEvent(JSONObject().put("cmd", "cut"))
                                return true
                            }
                            else -> {
                                val u = event.unicodeChar
                                if (u != 0 && !event.isCtrlPressed && !event.isAltPressed) {
                                    val ch = String(Character.toChars(u))
                                    composingChars = 0
                                    nativeQueueImeText(ch, 0)
                                    return true
                                }
                            }
                        }
                    } else if (event.action == KeyEvent.ACTION_MULTIPLE) {
                        val chars = event.characters
                        if (!chars.isNullOrEmpty()) {
                            composingChars = 0
                            nativeQueueImeText(chars, 0)
                            return true
                        }
                    }
                    return superDispatchKeyEventRaw(event)
                }

                override fun performContextMenuAction(id: Int): Boolean {
                    when (id) {
                        android.R.id.paste, android.R.id.pasteAsPlainText -> {
                            composingChars = 0
                            syncClipboardFromAndroid()
                            queueImeEvent(JSONObject().put("cmd", "paste"))
                            return true
                        }
                        android.R.id.copy -> {
                            queueImeEvent(JSONObject().put("cmd", "copy"))
                            return true
                        }
                        android.R.id.cut -> {
                            composingChars = 0
                            queueImeEvent(JSONObject().put("cmd", "cut"))
                            return true
                        }
                        android.R.id.selectAll -> {
                            queueImeEvent(JSONObject().put("cmd", "selectAll"))
                            return true
                        }
                    }
                    return super.performContextMenuAction(id)
                }
            }
        }
    }

    private val ipcDir: File by lazy { File(filesDir, "ipc").apply { mkdirs() } }
    private val inboxDir: File by lazy { File(filesDir, "inbox").apply { mkdirs() } }
    private val shareDir: File by lazy { File(filesDir, "share").apply { mkdirs() } }
    private val docsDir: File by lazy { File(getExternalFilesDir(null) ?: filesDir, "Documents").apply { mkdirs() } }
    private var imeView: ImeBridgeView? = null
    private var imeShowPending = false
    private var observer: FileObserver? = null
    private var docsObserver: FileObserver? = null
    private var pending: PendingRequest? = null
    private var lastOpenedDocUri: Uri? = null
    private var lastPublishedClip: String? = null
    private var lastClipTimestamp: Long = 0L
    private var lastHoverIpcMs: Long = 0L
    private var lastCursorIconName: String = ""
    private var backHandledOnDown: Boolean = false
    @Volatile
    private var imeState: ImeStateSnapshot = ImeStateSnapshot()
    @Volatile
    private var publishingClip: Boolean = false
    private val scanning = AtomicBoolean(false)
    private val imeSeq = AtomicLong(1)
    private val safTargets = ConcurrentHashMap<String, Uri>()
    private val safMirrorLock = Any()
    private val safMirrorVersions = HashMap<String, MirrorVersion?>()
    private val clipListener = ClipboardManager.OnPrimaryClipChangedListener {
        if (!publishingClip) {
            runOnUiThread { syncClipboardFromAndroid() }
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        ipcDir.mkdirs()
        inboxDir.mkdirs()
        shareDir.mkdirs()
        docsDir.mkdirs()
        loadPersistedSafTargets()
        installBundledWindowsFonts()
        writeDeviceLocaleHint()
        super.onCreate(savedInstanceState)
        val bridge = ImeBridgeView(this)
        addContentView(bridge, ViewGroup.LayoutParams(1, 1))
        imeView = bridge
        hideSystemBars()
        installWindowInsetsObserver()
        registerClipboardListener()
        startWatchingIpc()
        startWatchingDocs()
        handleIncomingIntent(intent)
        scanIpcDir()
    }

    private fun installBundledWindowsFonts() {
        val fontsDir = File(filesDir, "settings/fonts")
        fontsDir.mkdirs()
        val fontNames = try {
            assets.list("win_fonts") ?: emptyArray()
        } catch (_: Exception) {
            return
        }
        val buf = ByteArray(64 * 1024)
        for (name in fontNames) {
            val outFile = File(fontsDir, name)
            if (outFile.isFile && outFile.length() > 0L) continue
            val tmpFile = File(fontsDir, "$name.tmp")
            try {
                assets.open("win_fonts/$name").use { input ->
                    tmpFile.outputStream().use { output ->
                        while (true) {
                            val read = input.read(buf)
                            if (read <= 0) break
                            output.write(buf, 0, read)
                        }
                    }
                }
                tmpFile.renameTo(outFile)
            } catch (e: Exception) {
                tmpFile.delete()
                Log.w("WordCraftFonts", "Failed to unpack font $name", e)
            }
        }
    }

    private fun writeDeviceLocaleHint() {
        val tag = Locale.getDefault().toLanguageTag()
        val tmp = File(ipcDir, "locale.tmp")
        val dst = File(ipcDir, "locale.txt")
        tmp.writeText(tag, Charsets.UTF_8)
        tmp.renameTo(dst)
    }

    private fun hideSystemBars() {
        val w = window ?: return
        WindowCompat.setDecorFitsSystemWindows(w, false)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
            w.attributes = w.attributes.apply {
                layoutInDisplayCutoutMode = WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES
            }
        }
        val controller = WindowCompat.getInsetsController(w, w.decorView)
        controller.systemBarsBehavior = WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
        controller.hide(WindowInsetsCompat.Type.systemBars())
    }

    private fun wakeNativeUi() {
        try {
            nativeWake()
        } catch (_: UnsatisfiedLinkError) {
        }
    }

    private fun showImeBridge() {
        imeShowPending = true
        applyPendingImeShow()
    }

    private fun applyPendingImeShow() {
        val v = imeView ?: return
        if (!imeShowPending || !v.hasWindowFocus() || !v.requestFocus()) return
        imeShowPending = false
        WindowCompat.getInsetsController(window, v).show(WindowInsetsCompat.Type.ime())
    }

    private fun hideImeBridge() {
        imeShowPending = false
        val v = imeView ?: return
        WindowCompat.getInsetsController(window, v).hide(WindowInsetsCompat.Type.ime())
        v.clearFocus()
    }

    private fun installWindowInsetsObserver() {
        val target: View = window?.decorView ?: return
        ViewCompat.setOnApplyWindowInsetsListener(target) { view, insets ->
            publishSafeInsets(view, insets)
            insets
        }
        ViewCompat.requestApplyInsets(target)
    }

    private fun publishSafeInsets(view: View, insets: WindowInsetsCompat) {
        if (view.width == 0 || view.height == 0) {
            view.post { ViewCompat.requestApplyInsets(view) }
            return
        }
        val cutout = insets.getInsets(WindowInsetsCompat.Type.displayCutout())
        val ime = insets.getInsets(WindowInsetsCompat.Type.ime())
        val imeVisible = insets.isVisible(WindowInsetsCompat.Type.ime())
        val loc = IntArray(2)
        view.getLocationOnScreen(loc)
        val winLeft = loc[0]
        val winTop = loc[1]
        val leftOverlap = (cutout.left - winLeft).coerceAtLeast(0)
        val topOverlap = (cutout.top - winTop).coerceAtLeast(0)
        val rawRightOverlap: Int
        val rawBottomOverlap: Int
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            val maxBounds = windowManager.maximumWindowMetrics.bounds
            val gapRight = (maxBounds.right - (winLeft + view.width)).coerceAtLeast(0)
            val gapBottom = (maxBounds.bottom - (winTop + view.height)).coerceAtLeast(0)
            rawRightOverlap = (cutout.right - gapRight).coerceAtLeast(0)
            rawBottomOverlap = (maxOf(cutout.bottom, ime.bottom) - gapBottom).coerceAtLeast(0)
        } else {
            rawRightOverlap = cutout.right
            rawBottomOverlap = maxOf(cutout.bottom, ime.bottom)
        }
        val payload = JSONObject()
            .put("left", leftOverlap)
            .put("top", topOverlap)
            .put("right", rawRightOverlap)
            .put("bottom", rawBottomOverlap)
            .put("imeVisible", imeVisible)
            .toString()
        val tmp = File(ipcDir, "insets.tmp")
        val dst = File(ipcDir, "insets.json")
        tmp.writeText(payload, Charsets.UTF_8)
        tmp.renameTo(dst)
        wakeNativeUi()
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        handleIncomingIntent(intent)
    }

    override fun onResume() {
        super.onResume()
        hideSystemBars()
        syncClipboardFromAndroid()
        scanIpcDir()
    }

    override fun onPause() {
        val flagTmp = File(ipcDir, "flush_recovery.tmp")
        val flag = File(ipcDir, "flush_recovery.flag")
        try {
            flagTmp.writeText("1", Charsets.UTF_8)
            flagTmp.renameTo(flag)
            wakeNativeUi()
        } catch (_: Exception) {
        }
        syncDirtySafMirrors()
        super.onPause()
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (hasFocus) {
            hideSystemBars()
            applyPendingImeShow()
            syncClipboardFromAndroid()
        }
    }

    override fun onDestroy() {
        unregisterClipboardListener()
        observer?.stopWatching()
        observer = null
        docsObserver?.stopWatching()
        docsObserver = null
        syncDirtySafMirrors()
        super.onDestroy()
    }

    private fun superDispatchKeyEventRaw(event: KeyEvent): Boolean {
        return super.dispatchKeyEvent(event)
    }

    override fun dispatchGenericMotionEvent(event: MotionEvent): Boolean {
        if (event.isFromSource(InputDevice.SOURCE_CLASS_POINTER)) {
            when (event.actionMasked) {
                MotionEvent.ACTION_SCROLL -> {
                    val v = event.getAxisValue(MotionEvent.AXIS_VSCROLL)
                    val h = event.getAxisValue(MotionEvent.AXIS_HSCROLL)
                    if (v != 0f || h != 0f) {
                        val mods = metaToModBits(event.metaState)
                        queueImeEvent(
                            JSONObject()
                                .put("hoverX", event.x.toDouble())
                                .put("hoverY", event.y.toDouble())
                                .put("wheelX", (-h).toDouble())
                                .put("wheelY", v.toDouble())
                                .put("mods", mods)
                        )
                        return true
                    }
                }
                MotionEvent.ACTION_HOVER_MOVE -> {
                    val nowMs = android.os.SystemClock.uptimeMillis()
                    if (nowMs - lastHoverIpcMs >= 32L) {
                        lastHoverIpcMs = nowMs
                        queueImeEvent(
                            JSONObject()
                                .put("hoverX", event.x.toDouble())
                                .put("hoverY", event.y.toDouble())
                        )
                    }
                }
            }
        }
        return super.dispatchGenericMotionEvent(event)
    }

    override fun dispatchKeyEvent(event: KeyEvent): Boolean {
        if (event.keyCode == KeyEvent.KEYCODE_BACK) {
            if (event.action == KeyEvent.ACTION_DOWN) {
                if (event.repeatCount == 0 && File(ipcDir, "has_back_overlay.flag").isFile) {
                    backHandledOnDown = true
                    queueImeEvent(JSONObject().put("cmd", "escape"))
                    return true
                }
                backHandledOnDown = false
            } else if (event.action == KeyEvent.ACTION_UP && backHandledOnDown) {
                backHandledOnDown = false
                return true
            }
        }
        if (handleCopyKeyEvent(event) || handleNavOrModifiedKeyEvent(event, fromImeConnection = false)) {
            return true
        }
        if (event.action == KeyEvent.ACTION_MULTIPLE) {
            val chars = event.characters
            if (!chars.isNullOrEmpty()) {
                nativeQueueImeText(chars, 0)
                return true
            }
        }
        if (event.action == KeyEvent.ACTION_DOWN) {
            when (event.keyCode) {
                KeyEvent.KEYCODE_PASTE -> {
                    syncClipboardFromAndroid()
                    queueImeEvent(JSONObject().put("cmd", "paste"))
                    return true
                }
                KeyEvent.KEYCODE_COPY -> {
                    queueImeEvent(JSONObject().put("cmd", "copy"))
                    return true
                }
                KeyEvent.KEYCODE_CUT -> {
                    queueImeEvent(JSONObject().put("cmd", "cut"))
                    return true
                }
            }
        }
        return super.dispatchKeyEvent(event)
    }

    override fun dispatchKeyShortcutEvent(event: KeyEvent): Boolean =
        handleCopyKeyEvent(event) || super.dispatchKeyShortcutEvent(event)

    private fun handleCopyKeyEvent(event: KeyEvent): Boolean {
        if (event.keyCode != KeyEvent.KEYCODE_C || !event.hasModifiers(KeyEvent.META_CTRL_ON)) {
            return false
        }
        return when (event.action) {
            KeyEvent.ACTION_DOWN -> {
                if (event.repeatCount == 0) queueImeEvent(JSONObject().put("cmd", "copy"))
                true
            }
            KeyEvent.ACTION_UP -> true
            else -> false
        }
    }

    private fun metaToModBits(meta: Int): Int {
        var bits = 0
        if ((meta and KeyEvent.META_SHIFT_ON) != 0) bits = bits or 1
        if ((meta and KeyEvent.META_CTRL_ON) != 0) bits = bits or 2
        if ((meta and KeyEvent.META_ALT_ON) != 0) bits = bits or 4
        return bits
    }

    private fun hardwareOrNavKeyName(event: KeyEvent, fromImeConnection: Boolean): String? {
        return when (event.keyCode) {
            KeyEvent.KEYCODE_DPAD_LEFT -> "ArrowLeft"
            KeyEvent.KEYCODE_DPAD_RIGHT -> "ArrowRight"
            KeyEvent.KEYCODE_DPAD_UP -> "ArrowUp"
            KeyEvent.KEYCODE_DPAD_DOWN -> "ArrowDown"
            KeyEvent.KEYCODE_MOVE_HOME -> "Home"
            KeyEvent.KEYCODE_MOVE_END -> "End"
            KeyEvent.KEYCODE_PAGE_UP -> "PageUp"
            KeyEvent.KEYCODE_PAGE_DOWN -> "PageDown"
            KeyEvent.KEYCODE_INSERT -> "Insert"
            KeyEvent.KEYCODE_ESCAPE -> "Escape"
            KeyEvent.KEYCODE_F1 -> "F1"
            KeyEvent.KEYCODE_F2 -> "F2"
            KeyEvent.KEYCODE_F3 -> "F3"
            KeyEvent.KEYCODE_F4 -> "F4"
            KeyEvent.KEYCODE_F5 -> "F5"
            KeyEvent.KEYCODE_F6 -> "F6"
            KeyEvent.KEYCODE_F7 -> "F7"
            KeyEvent.KEYCODE_F8 -> "F8"
            KeyEvent.KEYCODE_F9 -> "F9"
            KeyEvent.KEYCODE_F10 -> "F10"
            KeyEvent.KEYCODE_F11 -> "F11"
            KeyEvent.KEYCODE_F12 -> "F12"
            KeyEvent.KEYCODE_DEL -> if (!fromImeConnection && (event.flags and KeyEvent.FLAG_SOFT_KEYBOARD) == 0) "Backspace" else null
            KeyEvent.KEYCODE_FORWARD_DEL -> if (!fromImeConnection && (event.flags and KeyEvent.FLAG_SOFT_KEYBOARD) == 0) "Delete" else null
            KeyEvent.KEYCODE_ENTER, KeyEvent.KEYCODE_NUMPAD_ENTER -> if (!fromImeConnection && (event.flags and KeyEvent.FLAG_SOFT_KEYBOARD) == 0) "Enter" else null
            KeyEvent.KEYCODE_TAB -> if (!fromImeConnection && (event.flags and KeyEvent.FLAG_SOFT_KEYBOARD) == 0) "Tab" else null
            else -> {
                if (!event.isCtrlPressed && !event.isAltPressed) return null
                when (event.keyCode) {
                    in KeyEvent.KEYCODE_A..KeyEvent.KEYCODE_Z ->
                        ('A' + (event.keyCode - KeyEvent.KEYCODE_A)).toString()
                    in KeyEvent.KEYCODE_0..KeyEvent.KEYCODE_9 ->
                        ('0' + (event.keyCode - KeyEvent.KEYCODE_0)).toString()
                    KeyEvent.KEYCODE_SPACE -> "Space"
                    KeyEvent.KEYCODE_PLUS, KeyEvent.KEYCODE_EQUALS, KeyEvent.KEYCODE_NUMPAD_ADD -> "Plus"
                    KeyEvent.KEYCODE_MINUS, KeyEvent.KEYCODE_NUMPAD_SUBTRACT -> "Minus"
                    KeyEvent.KEYCODE_LEFT_BRACKET -> "OpenBracket"
                    KeyEvent.KEYCODE_RIGHT_BRACKET -> "CloseBracket"
                    KeyEvent.KEYCODE_COMMA -> "Comma"
                    KeyEvent.KEYCODE_PERIOD -> "Period"
                    KeyEvent.KEYCODE_SEMICOLON -> "Semicolon"
                    KeyEvent.KEYCODE_SLASH -> "Slash"
                    KeyEvent.KEYCODE_BACKSLASH -> "Backslash"
                    KeyEvent.KEYCODE_APOSTROPHE -> "Quote"
                    KeyEvent.KEYCODE_GRAVE -> "Backtick"
                    else -> null
                }
            }
        }
    }

    private fun handleNavOrModifiedKeyEvent(event: KeyEvent, fromImeConnection: Boolean): Boolean {
        val action = event.action
        if (action != KeyEvent.ACTION_DOWN && action != KeyEvent.ACTION_UP) return false
        val name = hardwareOrNavKeyName(event, fromImeConnection) ?: return false
        if (action == KeyEvent.ACTION_DOWN && event.isCtrlPressed && name == "V") {
            syncClipboardFromAndroid()
        }
        queueImeEvent(
            JSONObject()
                .put("key", name)
                .put("keyPressed", action == KeyEvent.ACTION_DOWN)
                .put("keyRepeat", event.repeatCount > 0)
                .put("mods", metaToModBits(event.metaState))
        )
        return true
    }

    private fun queueImeEvent(payload: JSONObject) {
        nativeQueueImeEvent(payload.toString())
    }

    private fun registerClipboardListener() {
        val cm = getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager ?: return
        try {
            cm.addPrimaryClipChangedListener(clipListener)
        } catch (_: Exception) {
        }
    }

    private fun unregisterClipboardListener() {
        val cm = getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager ?: return
        try {
            cm.removePrimaryClipChangedListener(clipListener)
        } catch (_: Exception) {
        }
    }

    private fun startWatchingIpc() {
        val mask = FileObserver.MOVED_TO or FileObserver.CLOSE_WRITE
        val created = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            object : FileObserver(ipcDir, mask) {
                override fun onEvent(event: Int, path: String?) {
                    handleIpcEvent(path)
                }
            }
        } else {
            @Suppress("DEPRECATION")
            object : FileObserver(ipcDir.absolutePath, mask) {
                override fun onEvent(event: Int, path: String?) {
                    handleIpcEvent(path)
                }
            }
        }
        created.startWatching()
        observer = created
    }

    private fun startWatchingDocs() {
        val mask = FileObserver.MOVED_TO or FileObserver.CLOSE_WRITE
        val created = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            object : FileObserver(docsDir, mask) {
                override fun onEvent(event: Int, path: String?) {
                    if (path != null && !path.endsWith(".tmp")) {
                        syncMirrorFileIfTracked(File(docsDir, path))
                    }
                }
            }
        } else {
            @Suppress("DEPRECATION")
            object : FileObserver(docsDir.absolutePath, mask) {
                override fun onEvent(event: Int, path: String?) {
                    if (path != null && !path.endsWith(".tmp")) {
                        syncMirrorFileIfTracked(File(docsDir, path))
                    }
                }
            }
        }
        created.startWatching()
        docsObserver = created
    }

    private fun mirrorVersion(file: File): MirrorVersion? {
        val attrs = try {
            Files.readAttributes(file.toPath(), BasicFileAttributes::class.java)
        } catch (_: NoSuchFileException) {
            return null
        }
        if (!attrs.isRegularFile) return null
        return MirrorVersion(attrs.lastModifiedTime(), attrs.size(), attrs.fileKey())
    }

    private fun syncMirrorFileIfTracked(file: File) = synchronized(safMirrorLock) {
        val abs = file.absolutePath
        val uri = safTargets[abs] ?: return@synchronized
        if (!safMirrorVersions.containsKey(abs)) return@synchronized
        val version = try {
            mirrorVersion(file)
        } catch (_: IOException) {
            return@synchronized
        } ?: return@synchronized
        if (safMirrorVersions[abs] == version) return@synchronized
        if (writeFileToUri(file, uri)) {
            safMirrorVersions[abs] = version
        }
    }

    private fun syncDirtySafMirrors() {
        for (abs in safTargets.keys) {
            syncMirrorFileIfTracked(File(abs))
        }
    }

    private fun handleIpcEvent(path: String?) {
        if (path == null) return
        if (path == "clip_out.txt" ||
            path == "kbd_cmd.json" ||
            path == "cursor_icon.txt" ||
            path == "surrounding_state.json" ||
            (path.startsWith("req_") && path.endsWith(".json"))
        ) {
            runOnUiThread { scanIpcDir() }
        }
    }

    private fun scanIpcDir() {
        if (!scanning.compareAndSet(false, true)) return
        try {
            val imeStateFile = File(ipcDir, "surrounding_state.json")
            if (imeStateFile.isFile) {
                val raw = try {
                    imeStateFile.readText(Charsets.UTF_8)
                } catch (_: Exception) {
                    ""
                }
                if (raw.isNotEmpty()) {
                    try {
                        val obj = JSONObject(raw)
                        imeState = ImeStateSnapshot(
                            text = obj.optString("text", ""),
                            selStart = obj.optInt("selStart", 0),
                            selEnd = obj.optInt("selEnd", 0),
                        )
                    } catch (_: Exception) {
                    }
                }
            }

            val cursorFile = File(ipcDir, "cursor_icon.txt")
            if (cursorFile.isFile) {
                val iconName = try {
                    cursorFile.readText(Charsets.UTF_8).trim()
                } catch (_: Exception) {
                    ""
                }
                if (iconName.isNotEmpty() && iconName != lastCursorIconName) {
                    lastCursorIconName = iconName
                    applyCursorIcon(iconName)
                }
            }

            val kbdCmd = File(ipcDir, "kbd_cmd.json")
            val kbdClaim = File(ipcDir, "kbd_cmd.reading")
            // Claim the current request so deleting it cannot discard a newer request.
            if (kbdCmd.renameTo(kbdClaim)) {
                val raw = try {
                    kbdClaim.readText(Charsets.UTF_8)
                } catch (_: Exception) {
                    ""
                } finally {
                    kbdClaim.delete()
                }
                if (raw.isNotEmpty()) {
                    try {
                        when (JSONObject(raw).optString("cmd")) {
                            "show", "showForce" -> showImeBridge()
                            "hide" -> hideImeBridge()
                        }
                    } catch (_: Exception) {
                    }
                }
            }

            val clipOut = File(ipcDir, "clip_out.txt")
            if (clipOut.isFile) {
                val text = clipOut.readText(Charsets.UTF_8)
                clipOut.delete()
                publishClipboardToAndroid(text)
            }

            ipcDir.listFiles { _, name ->
                name.startsWith("req_print_") && name.endsWith(".json")
            }?.minByOrNull { it.name }?.let { processPrintRequest(it) }

            ipcDir.listFiles { _, name ->
                name.startsWith("req_share_") && name.endsWith(".json")
            }?.minByOrNull { it.name }?.let { processShareRequest(it) }

            if (pending == null) {
                val reqFile = ipcDir.listFiles { _, name ->
                    name.startsWith("req_") &&
                        !name.startsWith("req_print_") &&
                        !name.startsWith("req_share_") &&
                        name.endsWith(".json")
                }?.minByOrNull { it.name }
                if (reqFile != null) {
                    processRequestFile(reqFile)
                }
            }
        } finally {
            scanning.set(false)
        }
    }

    private fun applyCursorIcon(name: String) {
        val sysId = when (name) {
            "text" -> PointerIcon.TYPE_TEXT
            "hand" -> PointerIcon.TYPE_HAND
            "grab" -> PointerIcon.TYPE_GRAB
            "grabbing" -> PointerIcon.TYPE_GRABBING
            "crosshair" -> PointerIcon.TYPE_CROSSHAIR
            "hResize" -> PointerIcon.TYPE_HORIZONTAL_DOUBLE_ARROW
            "vResize" -> PointerIcon.TYPE_VERTICAL_DOUBLE_ARROW
            "nwseResize" -> PointerIcon.TYPE_TOP_LEFT_DIAGONAL_DOUBLE_ARROW
            "neswResize" -> PointerIcon.TYPE_TOP_RIGHT_DIAGONAL_DOUBLE_ARROW
            "allScroll" -> PointerIcon.TYPE_ALL_SCROLL
            "notAllowed" -> PointerIcon.TYPE_NO_DROP
            "wait" -> PointerIcon.TYPE_WAIT
            "none" -> PointerIcon.TYPE_NULL
            else -> PointerIcon.TYPE_ARROW
        }
        val icon = PointerIcon.getSystemIcon(this, sysId)
        window?.decorView?.pointerIcon = icon
        imeView?.pointerIcon = icon
    }

    private fun processPrintRequest(reqFile: File) {
        val json = try {
            JSONObject(reqFile.readText(Charsets.UTF_8))
        } catch (_: Exception) {
            reqFile.delete()
            return
        }
        reqFile.delete()
        val pdfPath = json.optString("pdfPath", "")
        val jobName = json.optString("jobName", "WordCraft").ifBlank { "WordCraft" }
        val pdfFile = if (pdfPath.isNotEmpty()) File(pdfPath) else null
        if (pdfFile == null || !pdfFile.isFile) return

        val pm = getSystemService(Context.PRINT_SERVICE) as? PrintManager ?: return
        val adapter = object : PrintDocumentAdapter() {
            override fun onLayout(
                oldAttributes: PrintAttributes?,
                newAttributes: PrintAttributes?,
                cancellationSignal: CancellationSignal?,
                callback: LayoutResultCallback?,
                extras: Bundle?,
            ) {
                if (cancellationSignal?.isCanceled == true) {
                    callback?.onLayoutCancelled()
                    return
                }
                val info = PrintDocumentInfo.Builder(jobName)
                    .setContentType(PrintDocumentInfo.CONTENT_TYPE_DOCUMENT)
                    .setPageCount(PrintDocumentInfo.PAGE_COUNT_UNKNOWN)
                    .build()
                callback?.onLayoutFinished(info, true)
            }

            override fun onWrite(
                pages: Array<out PageRange>?,
                destination: ParcelFileDescriptor?,
                cancellationSignal: CancellationSignal?,
                callback: WriteResultCallback?,
            ) {
                if (destination == null) {
                    callback?.onWriteFailed("Missing destination")
                    return
                }
                try {
                    FileInputStream(pdfFile).use { input ->
                        FileOutputStream(destination.fileDescriptor).use { output ->
                            val buf = ByteArray(64 * 1024)
                            while (true) {
                                if (cancellationSignal?.isCanceled == true) {
                                    callback?.onWriteCancelled()
                                    return
                                }
                                val read = input.read(buf)
                                if (read <= 0) break
                                output.write(buf, 0, read)
                            }
                            output.flush()
                        }
                    }
                    callback?.onWriteFinished(arrayOf(PageRange.ALL_PAGES))
                } catch (e: Exception) {
                    callback?.onWriteFailed(e.message ?: "Print write error")
                }
            }

            override fun onFinish() {
                pdfFile.delete()
            }
        }
        try {
            pm.print(jobName, adapter, null)
        } catch (e: Exception) {
            pdfFile.delete()
            Log.w("WordCraftPrint", "PrintManager failed", e)
        }
    }

    private fun processShareRequest(reqFile: File) {
        val json = try {
            JSONObject(reqFile.readText(Charsets.UTF_8))
        } catch (_: Exception) {
            reqFile.delete()
            return
        }
        reqFile.delete()
        val filePath = json.optString("filePath", "")
        val mimeType = json.optString("mimeType", "application/octet-stream")
        val title = json.optString("title", "Share document")
        val src = if (filePath.isNotEmpty()) File(filePath) else null
        if (src == null || !src.isFile) return
        try {
            val uri = FileProvider.getUriForFile(this, "${packageName}.fileprovider", src)
            val send = Intent(Intent.ACTION_SEND).apply {
                type = mimeType
                putExtra(Intent.EXTRA_STREAM, uri)
                addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
            }
            startActivity(Intent.createChooser(send, title))
        } catch (e: Exception) {
            Log.w("WordCraftShare", "Share intent failed", e)
        }
    }

    private fun processRequestFile(reqFile: File) {
        val json = try {
            JSONObject(reqFile.readText(Charsets.UTF_8))
        } catch (_: Exception) {
            return
        }
        val id = json.optLong("id", -1L)
        if (id < 0L) return
        val resFile = File(ipcDir, "res_$id.json")
        if (resFile.exists()) return

        val kind = json.optString("kind", "open")
        val purpose = json.optString("purpose", "document")
        val multiple = json.optBoolean("multiple", false)
        val saveAs = json.optBoolean("saveAs", true)
        val fileName = json.optString("fileName", "Document.docx").ifBlank { "Document.docx" }
        val bytesPath = if (json.isNull("bytesPath")) null else json.optString("bytesPath", "")

        val req = PendingRequest(
            id = id,
            kind = kind,
            purpose = purpose,
            saveAs = saveAs,
            fileName = fileName,
            bytesPath = bytesPath?.takeIf { it.isNotEmpty() },
        )

        if (kind == "save") {
            if (!saveAs && purpose == "document") {
                val existingUri = lastOpenedDocUri ?: safTargets[File(docsDir, sanitizeFileName(fileName)).absolutePath]
                if (existingUri != null && writeStagedBytesToUri(req.bytesPath, existingUri)) {
                    writeResponse(id, JSONObject().put("status", "ok").put("fileName", fileName))
                    return
                }
            }
            pending = req
            val createIntent = Intent(Intent.ACTION_CREATE_DOCUMENT).apply {
                addCategory(Intent.CATEGORY_OPENABLE)
                type = mimeForName(fileName)
                putExtra(Intent.EXTRA_TITLE, fileName)
            }
            startActivityForResult(createIntent, REQ_SAVE)
        } else {
            pending = req
            val openIntent = Intent(Intent.ACTION_OPEN_DOCUMENT).apply {
                addCategory(Intent.CATEGORY_OPENABLE)
                type = "*/*"
                putExtra(Intent.EXTRA_ALLOW_MULTIPLE, multiple)
                val mimeTypes = mimeTypesForPurpose(purpose)
                if (mimeTypes.isNotEmpty()) {
                    putExtra(Intent.EXTRA_MIME_TYPES, mimeTypes)
                }
            }
            startActivityForResult(openIntent, REQ_OPEN)
        }
    }

    @Deprecated("Required for NativeActivity SAF results")
    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        super.onActivityResult(requestCode, resultCode, data)
        val req = pending ?: return
        pending = null

        if (resultCode != Activity.RESULT_OK || data == null) {
            writeResponse(req.id, JSONObject().put("status", "cancelled"))
            scanIpcDir()
            return
        }

        when (requestCode) {
            REQ_OPEN -> handleOpenResult(req, data)
            REQ_SAVE -> handleSaveResult(req, data)
            else -> writeResponse(req.id, JSONObject().put("status", "cancelled"))
        }
        scanIpcDir()
    }

    private fun allocateMirrorFile(displayName: String, uri: Uri): File {
        val existing = safTargets.entries.firstOrNull { it.value == uri }?.key
        if (existing != null) {
            return File(existing)
        }
        val safeName = sanitizeFileName(displayName)
        var candidate = File(docsDir, safeName)
        if (!safTargets.containsKey(candidate.absolutePath)) {
            return candidate
        }
        val dot = safeName.lastIndexOf('.')
        val stem = if (dot > 0) safeName.substring(0, dot) else safeName
        val ext = if (dot > 0) safeName.substring(dot) else ""
        var index = 1
        while (safTargets.containsKey(candidate.absolutePath)) {
            candidate = File(docsDir, "${stem}_$index$ext")
            index += 1
        }
        return candidate
    }

    private fun handleOpenResult(req: PendingRequest, data: Intent) {
        val uris = mutableListOf<Uri>()
        val clip = data.clipData
        if (clip != null) {
            for (i in 0 until clip.itemCount) {
                clip.getItemAt(i)?.uri?.let { uris.add(it) }
            }
        } else {
            data.data?.let { uris.add(it) }
        }

        if (uris.isEmpty()) {
            writeResponse(req.id, JSONObject().put("status", "cancelled"))
            return
        }

        if (uris.size == 1 && req.purpose == "document") {
            val uri = uris[0]
            takePersistablePermissions(uri)
            lastOpenedDocUri = uri
            try {
                val displayName = queryDisplayName(uri) ?: "Document.docx"
                val mirrorFile = allocateMirrorFile(displayName, uri)
                val staged = File.createTempFile(".saf-open-", ".tmp", docsDir)
                try {
                    copyUriToFile(uri, staged, MAX_OPEN_BYTES)
                    synchronized(safMirrorLock) {
                        val version = mirrorVersion(staged)
                        Files.move(staged.toPath(), mirrorFile.toPath(), StandardCopyOption.ATOMIC_MOVE)
                        safMirrorVersions[mirrorFile.absolutePath] = version
                        registerSafTarget(mirrorFile, uri)
                    }
                } finally {
                    staged.delete()
                }
                writeResponse(
                    req.id,
                    JSONObject()
                        .put("status", "ok")
                        .put("localPath", mirrorFile.absolutePath),
                )
            } catch (e: Exception) {
                writeResponse(
                    req.id,
                    JSONObject()
                        .put("status", "error")
                        .put("error", e.message ?: "Failed to read selected file"),
                )
            }
            return
        }

        val stageDir = File(ipcDir, "res_${req.id}").apply { mkdirs() }
        val filesJson = JSONArray()
        try {
            for ((index, uri) in uris.withIndex()) {
                val displayName = queryDisplayName(uri) ?: "document_$index"
                val safeName = sanitizeFileName(displayName)
                val outFile = File(stageDir, "${index}_$safeName")
                copyUriToFile(uri, outFile, MAX_OPEN_BYTES)
                filesJson.put(
                    JSONObject()
                        .put("name", displayName)
                        .put("path", outFile.absolutePath),
                )
            }
            writeResponse(
                req.id,
                JSONObject()
                    .put("status", "ok")
                    .put("files", filesJson),
            )
        } catch (e: Exception) {
            stageDir.deleteRecursively()
            writeResponse(
                req.id,
                JSONObject()
                    .put("status", "error")
                    .put("error", e.message ?: "Failed to read selected file"),
            )
        }
    }

    private fun handleSaveResult(req: PendingRequest, data: Intent) {
        val uri = data.data
        if (uri == null) {
            writeResponse(req.id, JSONObject().put("status", "cancelled"))
            return
        }
        val savedName = queryDisplayName(uri) ?: req.fileName
        if (req.bytesPath == null) {
            takePersistablePermissions(uri)
            if (req.purpose == "document") {
                lastOpenedDocUri = uri
            }
            val mirrorFile = allocateMirrorFile(savedName, uri)
            synchronized(safMirrorLock) {
                rememberSafMirrorVersion(mirrorFile)
                registerSafTarget(mirrorFile, uri)
            }
            writeResponse(
                req.id,
                JSONObject()
                    .put("status", "ok")
                    .put("fileName", savedName)
                    .put("localPath", mirrorFile.absolutePath),
            )
            return
        }

        if (writeStagedBytesToUri(req.bytesPath, uri)) {
            if (req.purpose == "document") {
                takePersistablePermissions(uri)
                lastOpenedDocUri = uri
            }
            writeResponse(
                req.id,
                JSONObject()
                    .put("status", "ok")
                    .put("fileName", savedName),
            )
        } else {
            writeResponse(
                req.id,
                JSONObject()
                    .put("status", "error")
                    .put("error", "Could not write document to the chosen location"),
            )
        }
    }

    private fun writeFileToUri(source: File, uri: Uri): Boolean {
        if (!source.isFile) return false
        return try {
            val out = try {
                contentResolver.openOutputStream(uri, "wt")
            } catch (_: Exception) {
                contentResolver.openOutputStream(uri, "w")
            } ?: return false
            out.use { stream ->
                source.inputStream().use { input -> input.copyTo(stream) }
                stream.flush()
            }
            true
        } catch (_: Exception) {
            false
        }
    }

    private fun writeStagedBytesToUri(bytesPath: String?, uri: Uri): Boolean {
        val source = bytesPath?.let { File(it) } ?: return false
        return writeFileToUri(source, uri)
    }

    private fun loadPersistedSafTargets() {
        val prefs = getSharedPreferences(PREFS_SAF, Context.MODE_PRIVATE)
        for ((path, value) in prefs.all) {
            val uriStr = value as? String ?: continue
            try {
                safTargets[path] = Uri.parse(uriStr)
                // A mirror found at startup may be older than its provider document.
                rememberSafMirrorVersion(File(path))
            } catch (_: Exception) {
            }
        }
    }

    private fun rememberSafMirrorVersion(file: File) {
        val abs = file.absolutePath
        safMirrorVersions.remove(abs)
        try {
            safMirrorVersions[abs] = mirrorVersion(file)
        } catch (_: IOException) {
            // Sync requires a baseline so an unreadable mirror cannot be mistaken for a save.
        }
    }

    private fun registerSafTarget(file: File, uri: Uri) {
        val abs = file.absolutePath
        safTargets[abs] = uri
        try {
            getSharedPreferences(PREFS_SAF, Context.MODE_PRIVATE)
                .edit()
                .putString(abs, uri.toString())
                .apply()
        } catch (_: Exception) {
        }
    }

    private fun takePersistablePermissions(uri: Uri) {
        try {
            val flags = Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_GRANT_WRITE_URI_PERMISSION
            contentResolver.takePersistableUriPermission(uri, flags)
        } catch (_: Exception) {
        }
    }

    private fun writeResponse(id: Long, json: JSONObject) {
        val tmp = File(ipcDir, "res_$id.tmp")
        val target = File(ipcDir, "res_$id.json")
        tmp.writeText(json.toString(), Charsets.UTF_8)
        tmp.renameTo(target)
        wakeNativeUi()
    }

    private fun handleIncomingIntent(intent: Intent?) {
        if (intent == null) return
        val uri: Uri? = when (intent.action) {
            Intent.ACTION_VIEW, Intent.ACTION_EDIT -> intent.data
            Intent.ACTION_SEND -> {
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                    intent.getParcelableExtra(Intent.EXTRA_STREAM, Uri::class.java)
                } else {
                    @Suppress("DEPRECATION")
                    intent.getParcelableExtra(Intent.EXTRA_STREAM)
                }
            }
            else -> null
        }
        uri ?: return

        try {
            val displayName = queryDisplayName(uri) ?: "Document.docx"
            val stem = System.currentTimeMillis().toString() + "_" + sanitizeFileName(displayName)
            val payload = File(inboxDir, stem)
            val markerTmp = File(inboxDir, "$stem.ready.tmp")
            val marker = File(inboxDir, "$stem.ready")
            copyUriToFile(uri, payload, MAX_OPEN_BYTES)
            markerTmp.writeText(displayName, Charsets.UTF_8)
            markerTmp.renameTo(marker)
            lastOpenedDocUri = uri
            wakeNativeUi()
        } catch (_: Exception) {
            val prefix = System.currentTimeMillis().toString()
            val payload = File(inboxDir, prefix)
            val markerTmp = File(inboxDir, "$prefix.ready.tmp")
            val marker = File(inboxDir, "$prefix.ready")
            payload.delete()
            markerTmp.delete()
            marker.delete()
        }
    }

    private fun publishClipboardToAndroid(text: String) {
        val cm = getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager ?: return
        lastPublishedClip = text
        publishingClip = true
        try {
            cm.setPrimaryClip(ClipData.newPlainText("WordCraft", text))
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                lastClipTimestamp = cm.primaryClipDescription?.timestamp ?: 0L
            }
        } finally {
            publishingClip = false
        }
    }

    private fun isDirectlySupportedImageMime(mime: String?): Boolean {
        val lower = mime?.lowercase(Locale.ROOT)?.substringBefore(';')?.trim() ?: return false
        return lower == "image/png" ||
            lower == "image/jpeg" ||
            lower == "image/jpg" ||
            lower == "image/webp" ||
            lower == "image/gif" ||
            lower == "image/bmp" ||
            lower == "image/x-ms-bmp" ||
            lower == "image/tiff"
    }

    private fun stageImageUriToFile(uri: Uri, mimeHint: String?, dst: File): Boolean {
        val maxBytes = 64L * 1024L * 1024L
        val resolvedMime = mimeHint ?: contentResolver.getType(uri)
        val tmp = File(dst.parentFile ?: ipcDir, "${dst.name}.tmp")
        try {
            if (isDirectlySupportedImageMime(resolvedMime)) {
                copyUriToFile(uri, tmp, maxBytes)
                if (tmp.length() > 0L && tmp.renameTo(dst)) {
                    return true
                }
            }
            val bmp = contentResolver.openInputStream(uri)?.use { stream ->
                BitmapFactory.decodeStream(stream)
            } ?: return false
            try {
                tmp.outputStream().use { out ->
                    if (!bmp.compress(Bitmap.CompressFormat.PNG, 100, out)) {
                        return false
                    }
                    out.flush()
                }
                return tmp.length() > 0L && tmp.renameTo(dst)
            } finally {
                bmp.recycle()
            }
        } catch (e: Exception) {
            Log.w("WordCraftIme", "stageImageUriToFile failed uri=$uri mime=$resolvedMime", e)
            return false
        } finally {
            if (tmp.exists()) tmp.delete()
        }
    }

    private fun syncClipboardFromAndroid() {
        if (publishingClip) return
        val cm = getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager ?: return
        val desc = cm.primaryClipDescription ?: return
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            val ts = desc.timestamp
            if (ts != 0L && ts == lastClipTimestamp) return
            lastClipTimestamp = ts
        }
        val item = cm.primaryClip?.takeIf { it.itemCount > 0 }?.getItemAt(0) ?: return
        val uri = item.uri
        val rawText = item.text?.toString()
        val uriMime = uri?.let { contentResolver.getType(it) }
        val descHasImage = (0 until desc.mimeTypeCount).any {
            desc.getMimeType(it).startsWith("image/", ignoreCase = true)
        }
        Log.i("WordCraftIme", "syncClip uri=$uri uriMime=$uriMime descHasImg=$descHasImage rawLen=${rawText?.length}")
        val isImageClip = uri != null &&
            rawText.isNullOrBlank() &&
            (descHasImage || (uriMime?.startsWith("image/", ignoreCase = true) == true))
        if (isImageClip && uri != null) {
            val imgDst = File(ipcDir, "clip_img_in.bin")
            if (stageImageUriToFile(uri, uriMime, imgDst)) {
                Log.i("WordCraftIme", "staged clip_img_in.bin bytes=${imgDst.length()}")
                lastPublishedClip = null
                File(ipcDir, "clip_in.txt").delete()
                wakeNativeUi()
                return
            }
        }
        val text = item.coerceToText(this)?.toString() ?: return
        if (text == lastPublishedClip) return
        lastPublishedClip = text
        File(ipcDir, "clip_img_in.bin").delete()
        val tmp = File(ipcDir, "clip_in.tmp")
        val target = File(ipcDir, "clip_in.txt")
        tmp.writeText(text, Charsets.UTF_8)
        tmp.renameTo(target)
        wakeNativeUi()
    }

    private fun queryDisplayName(uri: Uri): String? {
        if (uri.scheme == "file") {
            return uri.lastPathSegment
        }
        contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use { cursor ->
            if (cursor.moveToFirst()) {
                val idx = cursor.getColumnIndex(OpenableColumns.DISPLAY_NAME)
                if (idx >= 0) {
                    return cursor.getString(idx)
                }
            }
        }
        return uri.lastPathSegment
    }

    private fun copyUriToFile(uri: Uri, dest: File, maxBytes: Long) {
        val input: InputStream = contentResolver.openInputStream(uri)
            ?: throw IllegalStateException("Unable to open selected document")
        input.use { stream ->
            dest.outputStream().use { out ->
                val buf = ByteArray(64 * 1024)
                var total = 0L
                while (true) {
                    val read = stream.read(buf)
                    if (read <= 0) break
                    total += read
                    if (total > maxBytes) {
                        throw IllegalStateException("File exceeds 512 MiB limit")
                    }
                    out.write(buf, 0, read)
                }
            }
        }
    }

    private fun sanitizeFileName(name: String): String {
        val cleaned = name.replace(Regex("[^A-Za-z0-9._-]"), "_")
        return cleaned.ifEmpty { "file" }
    }

    private fun mimeForName(name: String): String {
        return when (name.substringAfterLast('.', "").lowercase()) {
            "docx" -> "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
            "doc" -> "application/msword"
            "odt" -> "application/vnd.oasis.opendocument.text"
            "rtf" -> "application/rtf"
            "pdf" -> "application/pdf"
            "txt" -> "text/plain"
            "md" -> "text/markdown"
            "html", "htm" -> "text/html"
            "png" -> "image/png"
            else -> "application/octet-stream"
        }
    }

    private fun mimeTypesForPurpose(purpose: String): Array<String> {
        return when (purpose) {
            "picture" -> arrayOf("image/*")
            "font" -> arrayOf("font/*", "application/x-font-ttf", "application/x-font-otf", "application/octet-stream")
            else -> emptyArray()
        }
    }

    companion object {
        init {
            // NativeActivity starts the renderer, but ART resolves these JNI methods through the class loader.
            System.loadLibrary("wordcraft_android")
        }

        private const val REQ_OPEN = 4101
        private const val REQ_SAVE = 4102
        private const val MAX_OPEN_BYTES = 512L * 1024L * 1024L
        private const val PREFS_SAF = "wordcraft_saf_targets"

        @JvmStatic
        private external fun nativeWake()

        @JvmStatic
        private external fun nativeQueueImeText(text: String, delBefore: Int)

        @JvmStatic
        private external fun nativeQueueImeEvent(payload: String)
    }
}
