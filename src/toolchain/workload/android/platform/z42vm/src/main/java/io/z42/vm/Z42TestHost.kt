package io.z42.vm

import java.io.File

/** Android test-agent adapter for a staged corpus and its local output report. */
object Z42TestHost {
    init {
        System.loadLibrary("z42vm_jni")
    }

    fun runApp(
        appPath: String,
        entry: String? = null,
        libsDir: String? = null,
        args: Array<String>,
    ): Int {
        nativeLimitWorkers()
        val app = File(appPath).absoluteFile
        val resolver = DirectoryFileResolver(listOfNotNull(app.parentFile, libsDir?.let(::File)))
        return try {
            Z42VM(fileResolver = resolver).use { it.runApp(app.name, entry, args) }
            0
        } catch (error: Z42VMException) {
            android.util.Log.e("z42", "test app failed", error)
            error.status
        }
    }

    @JvmStatic
    private external fun nativeLimitWorkers()
}
