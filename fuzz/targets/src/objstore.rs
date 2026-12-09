//! Object-store response bodies: S3 and Azure XML (listings, error
//! documents, multipart, delete results, STS), GCS JSON (listings, error
//! bodies, token responses, ADC files) and the token responses of the
//! Azure identity sources.

use std::time::{Duration, Instant, UNIX_EPOCH};

use fsfast_azure::xml::Element as AzElement;
use fsfast_s3::xml::{self as s3xml, Element as S3Element};

use crate::alloc::{Budget, check};

/// Structural equality of the two XML trees (the Azure one also keeps
/// attributes, which the S3 one drops).
fn same_tree(a: &S3Element<'_>, b: &AzElement<'_>) -> bool {
    a.name == b.name
        && a.text == b.text
        && a.children.len() == b.children.len()
        && a.children
            .iter()
            .zip(&b.children)
            .all(|(x, y)| same_tree(x, y))
}

/// The two XML parsers (`fsfast_s3::xml` and `fsfast_azure::xml`) are the
/// same design; they must agree on acceptance and on the element tree.
fn xml_differential(data: &[u8]) {
    let s = S3Element::parse(data);
    let a = AzElement::parse(data);
    match (&s, &a) {
        (Ok(s), Ok(a)) => assert!(same_tree(s, a), "S3 and Azure XML trees differ"),
        (Err(_), Err(_)) => {}
        (s, a) => panic!(
            "S3 and Azure XML parsers disagree: s3 ok={} azure ok={}",
            s.is_ok(),
            a.is_ok()
        ),
    }
    if let Ok(a) = a {
        for c in &a.children {
            for (k, _) in &c.attrs {
                let _ = c.attr(k);
            }
        }
    }
}

/// Escape round trip: any text, escaped and wrapped in an element, parses
/// back to the same text (both parsers).
fn escape_round_trip(text: &str) {
    let mut doc = String::from("<a>");
    s3xml::escape_into(&mut doc, text);
    doc.push_str("</a>");
    let el = S3Element::parse(doc.as_bytes())
        .unwrap_or_else(|e| panic!("escaped text {text:?} does not parse: {e}"));
    assert_eq!(el.text, text, "S3 escape/parse round trip");
    let mut doc = String::from("<a>");
    fsfast_azure::xml::escape_into(&mut doc, text);
    doc.push_str("</a>");
    let el = AzElement::parse(doc.as_bytes())
        .unwrap_or_else(|e| panic!("escaped text {text:?} does not parse (azure): {e}"));
    assert_eq!(el.text, text, "Azure escape/parse round trip");
}

/// `s3_xml`: every S3/STS response parser on the same body, the XML
/// parser differential, and the escape round trip of the body as text.
pub fn s3_xml(data: &[u8]) {
    check("s3_xml", data.len(), Budget::DEFAULT, || {
        if let Ok(p) = s3xml::ListPage::parse(data) {
            assert!(
                p.objects.len() + p.delete_markers.len() + p.prefixes.len() <= data.len(),
                "more listing entries than bytes"
            );
        }
        let _ = s3xml::parse_list_buckets(data);
        let _ = s3xml::S3ErrorDoc::parse(data);
        let _ = s3xml::parse_upload_id(data);
        let _ = s3xml::parse_result_etag(data);
        let _ = s3xml::parse_delete_result(data);
        let _ = s3xml::parse_versioning_status(data);
        let _ = s3xml::parse_sts_credentials(data);
        if let Ok(el) = S3Element::parse(data) {
            let _ = el.find("Contents");
            let _ = el.child_string("Key");
        }
        xml_differential(data);
        if let Ok(text) = std::str::from_utf8(data) {
            escape_round_trip(text);
            let _ = s3xml::unescape(text);
        }
        0
    });
}

/// `azure_xml`: List Blobs / List Containers pages and error bodies, plus
/// the conversion of every listed blob to a `FileInfo`.
pub fn azure_xml(data: &[u8]) {
    check("azure_xml", data.len(), Budget::DEFAULT, || {
        if let Ok(p) = fsfast_azure::list::BlobPage::parse(data) {
            for e in &p.entries {
                if let fsfast_azure::list::ListEntry::Blob(b) = e {
                    let _ = b.to_info("c", false);
                    let _ = b.to_info("c", true);
                    let _ = b.is_dir_marker();
                    let _ = b.metadata_dir_flag();
                }
            }
        }
        let _ = fsfast_azure::list::ContainerPage::parse(data);
        let (code, msg) = fsfast_azure::error::parse_error_body(data);
        if let Some(c) = code {
            let _ = fsfast_azure::error::code_kind(&c);
        }
        let _ = msg;
        xml_differential(data);
        0
    });
}

/// `gcs_json`: the JSON response parsers of the GCS backend (listing
/// pages, object and bucket resources, error bodies, OAuth token
/// responses, ADC documents) and the Azure token-response parsers.
pub fn gcs_json(data: &[u8]) {
    check("gcs_json", data.len(), Budget::DEFAULT, || {
        let _ = fsfast_gcs::fuzz_list_page("bkt", data);
        if let Ok(m) = fsfast_gcs::fuzz_parse_json_object(data) {
            let _ = fsfast_gcs::info::object_info("bkt", m.clone());
            let _ = fsfast_gcs::info::bucket_info("bkt".into(), m.clone());
            let _ = fsfast_gcs::auth::adc::credentials_from_typed_info(&m, "fuzz");
            let _ = fsfast_gcs::auth::adc::credentials_from_token_info(&m);
        }
        let _ = fsfast_gcs::error::parse_body(data);
        let now = Instant::now();
        let _ = fsfast_gcs::auth::AccessToken::from_token_response(data, Some(now));
        // Azure identity token responses (a fixed clock).
        let t = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let _ = fsfast_azure::auth::token::parse_token_response(data, t);
        let _ = fsfast_azure::auth::token::AzureCli::parse_output(data, t);
        // AWS credential documents (ECS, IMDS, credential_process).
        if let Ok(v) = serde_json::from_slice::<serde_json::Value>(data) {
            let _ = fsfast_s3::credentials::credentials_from_json(&v, "fuzz");
        }
        0
    });
}

/// Seed inputs for the object-store targets.
pub fn seeds() -> Vec<(&'static str, Vec<u8>)> {
    let list_v2 = r#"<?xml version="1.0" encoding="UTF-8"?>
<ListBucketResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/"><Name>bucket</Name><Prefix>a/</Prefix><KeyCount>2</KeyCount><MaxKeys>1000</MaxKeys><Delimiter>/</Delimiter><EncodingType>url</EncodingType><IsTruncated>true</IsTruncated><NextContinuationToken>tok==</NextContinuationToken>
  <Contents><Key>a/b%20c.txt</Key><LastModified>2024-01-02T03:04:05.000Z</LastModified><ETag>&quot;abc&quot;</ETag><ChecksumAlgorithm>CRC32</ChecksumAlgorithm><Size>12</Size><Owner><ID>id</ID><DisplayName>me</DisplayName></Owner><StorageClass>STANDARD</StorageClass><RestoreStatus><IsRestoreInProgress>false</IsRestoreInProgress><RestoreExpiryDate>2024-02-01T00:00:00Z</RestoreExpiryDate></RestoreStatus></Contents>
  <CommonPrefixes><Prefix>a/d/</Prefix></CommonPrefixes>
</ListBucketResult>"#;
    let versions = r#"<ListVersionsResult><IsTruncated>false</IsTruncated><NextKeyMarker>k</NextKeyMarker><NextVersionIdMarker>v</NextVersionIdMarker><Version><Key>k</Key><VersionId>v1</VersionId><IsLatest>true</IsLatest><LastModified>2024-01-02T03:04:05Z</LastModified><ETag>"e"</ETag><Size>1</Size></Version><DeleteMarker><Key>k</Key><VersionId>v0</VersionId><IsLatest>false</IsLatest><LastModified>2023-01-02T03:04:05Z</LastModified></DeleteMarker></ListVersionsResult>"#;
    let err = r#"<?xml version="1.0"?><Error><Code>NoSuchKey</Code><Message>The key &lt;x&gt; does not exist</Message><Region>eu-west-1</Region><Condition>If-Match</Condition><Endpoint>s3.eu-west-1.amazonaws.com</Endpoint></Error>"#;
    let buckets = r#"<ListAllMyBucketsResult><Buckets><Bucket><Name>b1</Name><CreationDate>2020-01-01T00:00:00.000Z</CreationDate><BucketRegion>us-east-1</BucketRegion></Bucket></Buckets><ContinuationToken>c</ContinuationToken></ListAllMyBucketsResult>"#;
    let delete = r#"<DeleteResult><Deleted><Key>a</Key></Deleted><Error><Key>b</Key><Code>AccessDenied</Code><Message>no</Message></Error></DeleteResult>"#;
    let sts = r#"<AssumeRoleWithWebIdentityResponse><AssumeRoleWithWebIdentityResult><Credentials><AccessKeyId>AK</AccessKeyId><SecretAccessKey>SK</SecretAccessKey><SessionToken>ST</SessionToken><Expiration>2030-01-01T00:00:00Z</Expiration></Credentials></AssumeRoleWithWebIdentityResult></AssumeRoleWithWebIdentityResponse>"#;
    let mpu = r#"<InitiateMultipartUploadResult><Bucket>b</Bucket><Key>k</Key><UploadId>up-1</UploadId></InitiateMultipartUploadResult>"#;
    let copy = r#"<CopyObjectResult><ETag>"x"</ETag><LastModified>2024-01-01T00:00:00Z</LastModified></CopyObjectResult>"#;
    let doctype = "<!DOCTYPE x [<!ENTITY a \"b\">]><!-- c --><?pi x?><r a='1' b=\"2\"><![CDATA[<raw>]]>&#x41;&#66;</r>";
    let blobs = r#"<?xml version="1.0" encoding="utf-8"?><EnumerationResults ServiceEndpoint="http://127.0.0.1:10000/devstoreaccount1" ContainerName="c"><Prefix>a/</Prefix><Delimiter>/</Delimiter><Blobs><Blob><Name Encoded="true">a%2Fx.txt</Name><VersionId>2024-01-01T00:00:00.0000000Z</VersionId><IsCurrentVersion>true</IsCurrentVersion><Properties><Creation-Time>Tue, 02 Jan 2024 03:04:05 GMT</Creation-Time><Last-Modified>Tue, 02 Jan 2024 03:04:05 GMT</Last-Modified><Etag>0x8DC</Etag><Content-Length>5</Content-Length><Content-Type>text/plain</Content-Type><Content-MD5>XrY7u+Ae7tCTyyK7j1rNww==</Content-MD5><BlobType>BlockBlob</BlobType><AccessTier>Hot</AccessTier><LeaseStatus>unlocked</LeaseStatus><LeaseState>available</LeaseState><ServerEncrypted>true</ServerEncrypted></Properties><Metadata><hdi_isfolder>true</hdi_isfolder></Metadata></Blob><BlobPrefix><Name>a/sub/</Name></BlobPrefix></Blobs><NextMarker>m</NextMarker></EnumerationResults>"#;
    let containers = r#"<EnumerationResults><Containers><Container><Name>c1</Name><Properties><Last-Modified>Tue, 02 Jan 2024 03:04:05 GMT</Last-Modified><Etag>"0x1"</Etag><LeaseStatus>unlocked</LeaseStatus><PublicAccess>blob</PublicAccess></Properties><Metadata><k>v</k></Metadata></Container></Containers><NextMarker/></EnumerationResults>"#;
    let az_err = r#"<?xml version="1.0" encoding="utf-8"?><Error><Code>BlobNotFound</Code><Message>The specified blob does not exist.
RequestId:1</Message></Error>"#;
    let gcs_list = r#"{"kind":"storage#objects","prefixes":["a/b/"],"nextPageToken":"t","items":[{"kind":"storage#object","id":"bkt/a/x/1","name":"a/x","bucket":"bkt","generation":"1700000000000000","metageneration":"1","contentType":"text/plain","storageClass":"STANDARD","size":"12","md5Hash":"XrY7u+Ae7tCTyyK7j1rNww==","crc32c":"AAAAAA==","etag":"CJ","timeCreated":"2024-01-02T03:04:05.123Z","updated":"2024-01-02T03:04:05.123Z","metadata":{"k":"v"}}]}"#;
    let gcs_err = r#"{"error":{"code":404,"message":"No such object: bkt/x","errors":[{"message":"No such object","domain":"global","reason":"notFound"}]}}"#;
    let token = r#"{"access_token":"ya29.x","expires_in":3599,"token_type":"Bearer","expires_on":"1700003600"}"#;
    let adc = r#"{"type":"authorized_user","client_id":"c","client_secret":"s","refresh_token":"r","quota_project_id":"p"}"#;
    let cli = r#"{"accessToken":"t","expiresOn":"2024-01-01 00:00:00.000000","expires_on":1704067200,"tokenType":"Bearer"}"#;
    let ecs = r#"{"AccessKeyId":"AK","SecretAccessKey":"SK","Token":"T","Expiration":"2030-01-01T00:00:00Z"}"#;
    let mut out: Vec<(&'static str, Vec<u8>)> = Vec::new();
    for s in [
        list_v2, versions, err, buckets, delete, sts, mpu, copy, doctype,
    ] {
        out.push(("s3_xml", s.as_bytes().to_vec()));
    }
    for s in [blobs, containers, az_err, doctype] {
        out.push(("azure_xml", s.as_bytes().to_vec()));
    }
    for s in [gcs_list, gcs_err, token, adc, cli, ecs] {
        out.push(("gcs_json", s.as_bytes().to_vec()));
    }
    out
}
