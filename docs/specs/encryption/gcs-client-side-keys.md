<!-- Source: https://cloud.google.com/storage/docs/encryption/client-side-keys
     Retrieved 2026-12-17. Content licensed CC BY 4.0 by Google LLC; code samples Apache-2.0.
     Converted from HTML with pandoc; site navigation removed. -->

# Client-side encryption keys 

*Client-side encryption* helps you protect sensitive data before it leaves your environment for Cloud Storage. For other encryption options, see [Data encryption options](/storage/docs/encryption).

When you perform client-side encryption, you must create and manage your own encryption keys, and you must use your own tools to encrypt data prior to sending it to Cloud Storage. Data that you encrypt on the client side arrives at Cloud Storage in an encrypted state, and Cloud Storage has no knowledge of the keys you used to encrypt the data.

When Cloud Storage receives your data, it is encrypted a second time. This second encryption is called *server-side encryption*, which Cloud Storage manages. When you retrieve your data, Cloud Storage removes the server-side layer of encryption, but you must decrypt the client-side layer yourself.

You can use the open source cryptographic SDK, Tink, to perform client-side encryption, then protect your keys with Cloud Key Management Service. For more details, see [Client-side encryption with Tink and Cloud Key Management Service](/kms/docs/client-side-encryption).

**Warning:** Cloud Storage doesn't know if your data has already been encrypted on the client side and has no knowledge of your client-side encryption keys. You must securely manage your client-side keys and ensure that they are not lost. If you lose your keys, you are no longer able to read your data, and you continue to be charged for storage of your objects until you delete them.
