package dev.tn3w.latchat

import android.content.Context
import android.os.Build
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.AtomicFile
import java.io.File
import java.security.GeneralSecurityException
import java.security.KeyStore
import java.security.SecureRandom
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec
import javax.crypto.spec.SecretKeySpec
import uniffi.latchat.deriveKey

private const val STORE = "AndroidKeyStore"
private const val TRANSFORMATION = "AES/GCM/NoPadding"
private const val KEY_SIZE = 32
private const val SALT_SIZE = 16
private const val NONCE_SIZE = 12
private const val TAG_BITS = 128

enum class Lock { NONE, PHONE, PASSWORD }

class Vault(context: Context) {
    private val file = AtomicFile(File(context.noBackupFilesDir, "database.key"))

    val lock: Lock
        get() = if (exists()) Lock.entries[file.readFully()[0].toInt()] else Lock.NONE

    fun open(): ByteArray {
        if (exists()) return openCipher(storeKey(Lock.NONE), content()).decrypt(content())
        return random(KEY_SIZE).also(::removeLock)
    }

    fun open(password: String): ByteArray? {
        val content = content()
        val salt = content.copyOf(SALT_SIZE)
        val wrapped = content.copyOfRange(SALT_SIZE, content.size)
        val sealed = openCipher(storeKey(Lock.PASSWORD), wrapped).decrypt(wrapped)
        return try {
            openCipher(passwordKey(password, salt), sealed).decrypt(sealed)
        } catch (_: GeneralSecurityException) {
            null
        }
    }

    fun open(confirmed: Cipher): ByteArray = confirmed.decrypt(content())

    fun openingCipher(): Cipher = openCipher(storeKey(Lock.PHONE), content())

    fun sealingCipher(): Cipher = sealCipher(storeKey(Lock.PHONE))

    fun removeLock(key: ByteArray) =
        write(Lock.NONE, sealCipher(storeKey(Lock.NONE)).encrypt(key))

    fun lockWithPhone(key: ByteArray, confirmed: Cipher) =
        write(Lock.PHONE, confirmed.encrypt(key))

    fun lockWithPassword(key: ByteArray, password: String) {
        val salt = random(SALT_SIZE)
        val sealed = sealCipher(passwordKey(password, salt)).encrypt(key)
        val wrapped = sealCipher(storeKey(Lock.PASSWORD)).encrypt(sealed)
        write(Lock.PASSWORD, salt + wrapped)
    }

    private fun exists() = file.baseFile.exists()

    private fun content() = file.readFully().let { it.copyOfRange(1, it.size) }

    private fun write(lock: Lock, content: ByteArray) {
        val output = file.startWrite()
        output.write(byteArrayOf(lock.ordinal.toByte()) + content)
        file.finishWrite(output)
    }
}

private fun random(size: Int) = ByteArray(size).also(SecureRandom()::nextBytes)

private fun passwordKey(password: String, salt: ByteArray) =
    SecretKeySpec(deriveKey(password, salt), KeyProperties.KEY_ALGORITHM_AES)

private fun sealCipher(key: SecretKey) =
    Cipher.getInstance(TRANSFORMATION).apply { init(Cipher.ENCRYPT_MODE, key) }

private fun openCipher(key: SecretKey, sealed: ByteArray) =
    Cipher.getInstance(TRANSFORMATION).apply {
        val nonce = GCMParameterSpec(TAG_BITS, sealed, 0, NONCE_SIZE)
        init(Cipher.DECRYPT_MODE, key, nonce)
    }

private fun Cipher.encrypt(plain: ByteArray): ByteArray = iv + doFinal(plain)

private fun Cipher.decrypt(sealed: ByteArray): ByteArray =
    doFinal(sealed, NONCE_SIZE, sealed.size - NONCE_SIZE)

private fun storeKey(lock: Lock): SecretKey {
    val alias = lock.name
    val store = KeyStore.getInstance(STORE).apply { load(null) }
    (store.getKey(alias, null) as SecretKey?)?.let { return it }

    val purposes = KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT
    val specification = KeyGenParameterSpec.Builder(alias, purposes)
        .setKeySize(KEY_SIZE * 8)
        .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
        .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
    if (lock == Lock.PHONE && Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
        val methods =
            KeyProperties.AUTH_BIOMETRIC_STRONG or KeyProperties.AUTH_DEVICE_CREDENTIAL
        specification.setUserAuthenticationRequired(true)
        specification.setUserAuthenticationParameters(0, methods)
    }
    val generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, STORE)
    generator.init(specification.build())
    return generator.generateKey()
}
