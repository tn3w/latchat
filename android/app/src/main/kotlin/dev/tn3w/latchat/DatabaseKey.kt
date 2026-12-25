package dev.tn3w.latchat

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import java.io.File
import java.security.KeyStore
import java.security.SecureRandom
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

private const val STORE = "AndroidKeyStore"
private const val ALIAS = "database"
private const val TRANSFORMATION = "AES/GCM/NoPadding"
private const val NONCE_SIZE = 12
private const val TAG_BITS = 128

object DatabaseKey {
    fun load(context: Context): ByteArray {
        val file = File(context.noBackupFilesDir, "database.key")
        if (file.exists()) return unwrap(file.readBytes())

        val key = ByteArray(32).also(SecureRandom()::nextBytes)
        file.writeBytes(wrap(key))
        return key
    }

    private fun wrap(key: ByteArray): ByteArray {
        val cipher = Cipher.getInstance(TRANSFORMATION)
        cipher.init(Cipher.ENCRYPT_MODE, wrappingKey())
        return cipher.iv + cipher.doFinal(key)
    }

    private fun unwrap(wrapped: ByteArray): ByteArray {
        val cipher = Cipher.getInstance(TRANSFORMATION)
        val nonce = GCMParameterSpec(TAG_BITS, wrapped, 0, NONCE_SIZE)
        cipher.init(Cipher.DECRYPT_MODE, wrappingKey(), nonce)
        return cipher.doFinal(wrapped, NONCE_SIZE, wrapped.size - NONCE_SIZE)
    }

    private fun wrappingKey(): SecretKey {
        val store = KeyStore.getInstance(STORE).apply { load(null) }
        (store.getKey(ALIAS, null) as SecretKey?)?.let { return it }

        val purposes = KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT
        val specification = KeyGenParameterSpec.Builder(ALIAS, purposes)
            .setKeySize(256)
            .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
            .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
            .build()
        val generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, STORE)
        generator.init(specification)
        return generator.generateKey()
    }
}
