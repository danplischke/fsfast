<!--
Extracted from the GNU tar manual (version 1.35.90, 11 June 2026),
https://www.gnu.org/software/tar/manual/html_node/ , retrieved 2026-12-17.
Converted from HTML to Markdown with pandoc; navigation headers removed; pages concatenated.
No other changes.

Copyright (C) 1992, 1994-1997, 1999-2001, 2003-2017, 2021-2026 Free Software Foundation, Inc.

Permission is granted to copy, distribute and/or modify this document
under the terms of the GNU Free Documentation License, Version 1.3 or
any later version published by the Free Software Foundation; with the
Invariant Sections being "GNU General Public License", with the
Front-Cover Texts being "A GNU Manual", and with the Back-Cover Texts
as in (a) below.  A copy of the license is included in the section
entitled "GNU Free Documentation License" (here: LICENSE-gfdl-1.3.txt).

(a) The FSF's Back-Cover Text is: "You have the freedom to
copy and modify this GNU manual."
-->


<!-- source: https://www.gnu.org/software/tar/manual/html_node/Standard.html -->

<div id="Standard" class="unnumberedsec">

<span id="Basic-Tar-Format"></span>

### Basic Tar Format

> *(This message will disappear, once this node revised.)*

While an archive may contain many files, the archive itself is a single ordinary file. Like any other file, an archive file can be written to a storage device such as a tape or disk, sent through a pipe or over a network, saved on the active file system, or even stored in another archive. An archive file is not easy to read or manipulate without using the `tar` utility or Tar mode in GNU Emacs.

Physically, an archive consists of a series of file entries terminated by an end-of-archive entry, which consists of two 512 blocks of zero bytes. A file entry usually describes one of the files in the archive (an *archive member*), and consists of a file header and the contents of the file. File headers contain file names and statistics, checksum information which `tar` uses to detect file corruption, and information about file types.

Archives are permitted to have more than one member with the same member name. One way this situation can occur is if more than one version of a file has been stored in the archive. For information about adding new versions of a file to an archive, see [Updating an Archive](update.html).

In addition to entries describing archive members, an archive may contain entries which `tar` itself uses to store information. See [Including a Label in the Archive](label.html), for an example of such an archive entry.

A `tar` archive file contains a series of blocks. Each block contains `BLOCKSIZE` bytes. Although this format may be thought of as being on magnetic tape, other media are often used.

Each file archived is represented by a header block which describes the file, followed by zero or more blocks which give the contents of the file. At the end of the archive file there are two 512-byte blocks filled with binary zeros as an end-of-file marker. A reasonable system should write such end-of-file marker at the end of an archive, but must not assume that such a block exists when reading an archive. In particular, GNU `tar` does not treat missing end-of-file marker as an error and silently ignores the fact. You can instruct it to issue a warning, however, by using the `--warning=missing-zero-blocks` option (see [missing-zero-blocks](General-Warnings.html)).

The blocks may be *blocked* for physical I/O operations. Each record of `n` blocks (where `n` is set by the `--blocking-factor=``512-size` (`-b ``512-size`) option to `tar`) is written with a single ‘`write ()`’ operation. On magnetic tapes, the result of such a write is a single record. When writing an archive, the last record of blocks should be written at the full size, with blocks after the zero block containing all zeros. When reading an archive, a reasonable system should properly handle an archive whose last record is shorter than the rest, or which contains garbage records after a zero block.

The header block is defined in C as follows. In the GNU `tar` distribution, this is part of file `src/tar.h`:

<div class="example">

``` example

/* tar Header Block, from POSIX 1003.1-2024
   <https://pubs.opengroup.org/onlinepubs/9799919799/utilities/pax.html#tagtcjh_21>  */

/* POSIX header.  */

struct posix_header
{                              /* byte offset */
  char name[100];               /*   0 */
  char mode[8];                 /* 100 */
  char uid[8];                  /* 108 */
  char gid[8];                  /* 116 */
  char size[12];                /* 124 */
  char mtime[12];               /* 136 */
  char chksum[8];               /* 148 */
  char typeflag;                /* 156 */
  char linkname[100];           /* 157 */
  char magic[6];                /* 257 */
  char version[2];              /* 263 */
  char uname[32];               /* 265 */
  char gname[32];               /* 297 */
  char devmajor[8];             /* 329 */
  char devminor[8];             /* 337 */
  char prefix[155];             /* 345 */
                                /* 500 */
};

#define TMAGIC   "ustar"        /* ustar and a null */
#define TMAGLEN  6
#define TVERSION "00"           /* 00 and no null */
#define TVERSLEN 2

/* Values used in typeflag field.  */
enum
  {

    REGTYPE     = '0',          /* regular file */
    AREGTYPE    = '\0',         /* regular file */
    LNKTYPE     = '1',          /* link */
    SYMTYPE     = '2',          /* symbolic link */
    CHRTYPE     = '3',          /* character special */
    BLKTYPE     = '4',          /* block special */
    DIRTYPE     = '5',          /* directory */
    FIFOTYPE    = '6',          /* FIFO special */
    CONTTYPE    = '7',          /* contiguous; treated as a regular file */

    XHDTYPE     = 'x',          /* Extended header referring to the
                                   next file in the archive */
    XGLTYPE     = 'g'           /* Global extended header */
  };

/* Bits used in the mode field, values in octal.  */
enum
  {
    TSUID       = 04000,        /* set UID on execution */
    TSGID       = 02000,        /* set GID on execution */
    TSVTX       = 01000,        /* reserved */
                                /* file permissions */
    TUREAD      = 00400,        /* read by owner */
    TUWRITE     = 00200,        /* write by owner */
    TUEXEC      = 00100,        /* execute/search by owner */
    TGREAD      = 00040,        /* read by group */
    TGWRITE     = 00020,        /* write by group */
    TGEXEC      = 00010,        /* execute/search by group */
    TOREAD      = 00004,        /* read by other */
    TOWRITE     = 00002,        /* write by other */
    TOEXEC      = 00001         /* execute/search by other */
  };

/* tar Header Block, GNU extensions.  */

/* *BEWARE* *BEWARE* *BEWARE* that the following information is still
   boiling, and may change.  Even if the OLDGNU format description should be
   accurate, the so-called GNU format is not yet fully decided.  It is
   surely meant to use only extensions allowed by POSIX, but the sketch
   below repeats some ugliness from the OLDGNU format, which should rather
   go away.  Sparse files should be saved in such a way that they do *not*
   require two passes at archive creation time.  Huge files get some POSIX
   fields to overflow, alternate solutions have to be sought for this.  */

/* Descriptor for a single file hole.  */

struct sparse
{                              /* byte offset */
  char offset[12];              /*   0 */
  char numbytes[12];            /*  12 */
                                /*  24 */
};

/* Sparse files are not supported in POSIX ustar format.  For sparse files
   with a POSIX header, a GNU extra header is provided which holds overall
   sparse information and a few sparse descriptors.  When an old GNU header
   replaces both the POSIX header and the GNU extra header, it holds some
   sparse descriptors too.  Whether POSIX or not, if more sparse descriptors
   are still needed, they are put into as many successive sparse headers as
   necessary.  The following constants tell how many sparse descriptors fit
   in each kind of header able to hold them.  */

enum
  {
    SPARSES_IN_EXTRA_HEADER     = 16,
    SPARSES_IN_OLDGNU_HEADER    =  4,
    SPARSES_IN_SPARSE_HEADER    = 21
  };

/* Extension header for sparse files, used immediately after the GNU extra
   header, and used only if all sparse information cannot fit into that
   extra header.  There might even be many such extension headers, one after
   the other, until all sparse information has been recorded.  */

struct sparse_header
{                              /* byte offset */
  struct sparse sp[SPARSES_IN_SPARSE_HEADER];
                                /*   0 */
  char isextended;              /* 504 */
                                /* 505 */
};

/* The old GNU format header conflicts with POSIX format in such a way that
   POSIX archives may fool old GNU tar’s, and POSIX tar’s might well be
   fooled by old GNU tar archives.  An old GNU format header uses the space
   used by the prefix field in a POSIX header, and cumulates information
   normally found in a GNU extra header.  With an old GNU tar header, we
   never see any POSIX header nor GNU extra header.  Supplementary sparse
   headers are allowed, however.  */

struct oldgnu_header
{                              /* byte offset */
  char unused_pad1[345];        /*   0 */
  char atime[12];               /* 345 Incr. archive: atime of the file */
  char ctime[12];               /* 357 Incr. archive: ctime of the file */
  char offset[12];              /* 369 Multivolume archive: the offset of
                                   the start of this volume */
  char longnames[4];            /* 381 Not used */
  char unused_pad2;             /* 385 */
  struct sparse sp[SPARSES_IN_OLDGNU_HEADER];
                                /* 386 */
  char isextended;              /* 482 Sparse file: Extension sparse header
                                   follows */
  char realsize[12];            /* 483 Sparse file: Real size*/
                                /* 495 */
};

/* OLDGNU_MAGIC uses both magic and version fields, which are contiguous.
   Found in an archive, it indicates an old GNU header format, which will be
   hopefully become obsolescent.  With OLDGNU_MAGIC, uname and gname are
   valid, though the header is not truly POSIX conforming.  */
#define OLDGNU_MAGIC "ustar  "  /* 7 chars and a null */

/* The standards committee allows only capital A through capital Z for
   user-defined expansion.  Letters in use in other implementations include:

   ’A’ Solaris Access Control List
   ’E’ Solaris Extended Attribute File
   ’I’ Inode only, as in ’star’
   ’N’ Obsolete GNU tar, for file names too long for main header.  */

enum
  {
    /* This is a dir entry that contains the names of files that were in the
       dir at the time the dump was made.  */
    GNUTYPE_DUMPDIR = 'D',

    /* Identifies the *next* file on the tape as having a long linkname.  */
    GNUTYPE_LONGLINK = 'K',

    /* Identifies the *next* file on the tape as having a long name.  */
    GNUTYPE_LONGNAME = 'L',

    /* This is the continuation of a file that began on another volume.  */
    GNUTYPE_MULTIVOL = 'M',

    /* This is for sparse files.  */
    GNUTYPE_SPARSE = 'S',

    /* This file is a tape/volume header.  Ignore it on extraction.  */
    GNUTYPE_VOLHDR = 'V',

    /* Solaris extended header.  */
    SOLARIS_XHDTYPE = 'X'
  };

/* Jörg Schilling star header.  */

struct star_header
{                              /* byte offset */
  char name[100];               /*   0 */
  char mode[8];                 /* 100 */
  char uid[8];                  /* 108 */
  char gid[8];                  /* 116 */
  char size[12];                /* 124 */
  char mtime[12];               /* 136 */
  char chksum[8];               /* 148 */
  char typeflag;                /* 156 */
  char linkname[100];           /* 157 */
  char magic[6];                /* 257 */
  char version[2];              /* 263 */
  char uname[32];               /* 265 */
  char gname[32];               /* 297 */
  char devmajor[8];             /* 329 */
  char devminor[8];             /* 337 */
  char prefix[131];             /* 345 */
  char atime[12];               /* 476 */
  char ctime[12];               /* 488 */
                                /* 500 */
};

enum
  {
    SPARSES_IN_STAR_HEADER = 4,
    SPARSES_IN_STAR_EXT_HEADER = 21
  };

struct star_in_header
{
  char fill[345];       /*   0  Everything that is before t_prefix */
  char prefix[1];       /* 345  t_name prefix */
  char fill2;           /* 346  */
  char fill3[8];        /* 347  */
  char isextended;      /* 355  */
  struct sparse sp[SPARSES_IN_STAR_HEADER]; /* 356  */
  char realsize[12];    /* 452  Actual size of the file */
  char offset[12];      /* 464  Offset of multivolume contents */
  char atime[12];       /* 476  */
  char ctime[12];       /* 488  */
  char mfill[8];        /* 500  */
  char xmagic[4];       /* 508  "tar" */
};

struct star_ext_header
{
  struct sparse sp[SPARSES_IN_STAR_EXT_HEADER];
  char isextended;
};
```

</div>

All characters in header blocks are represented by using 8-bit characters in the local variant of ASCII. Each field within the structure is contiguous; that is, there is no padding used within the structure. Each character on the archive medium is stored contiguously.

Bytes representing the contents of files (after the header block of each file) are not translated in any way and are not constrained to represent characters in any character set. The `tar` format does not distinguish text files from binary files, and no translation of file contents is performed.

The `name`, `linkname`, `magic`, `uname`, and `gname` are null-terminated character strings. All other fields are zero-filled octal numbers in ASCII. Each numeric field of width `w` contains `w` minus 1 digits, and a null. (In the extended GNU format, the numeric fields can take other forms.)

The `name` field is the file name of the file, with directory names (if any) preceding the file name, separated by slashes.

The `mode` field provides nine bits specifying file permissions and three bits to specify the Set UID, Set GID, and Save Text (*sticky*) modes. Values for these bits are defined above. When special permissions are required to create a file with a given mode, and the user restoring files from the archive does not hold such permissions, the mode bit(s) specifying those special permissions are ignored. Modes which are not supported by the operating system restoring files from the archive will be ignored. Unsupported modes should be faked up when creating or updating an archive; e.g., the group permission could be copied from the *other* permission.

The `uid` and `gid` fields are the numeric user and group ID of the file owners, respectively. If the operating system does not support numeric user or group IDs, these fields should be ignored.

The `size` field is the size of the file in bytes; for archive members that are symbolic or hard links to another file, this field is specified as zero.

The `mtime` field represents the data modification time of the file at the time it was archived. It represents the integer number of seconds since January 1, 1970, 00:00 Coordinated Universal Time.

The `chksum` field represents the simple sum of all bytes in the header block. Each 8-bit byte in the header is added to an unsigned integer, initialized to zero, the precision of which shall be no less than seventeen bits. When calculating the checksum, the `chksum` field is treated as if it were filled with spaces (ASCII 32).

The `typeflag` field specifies the type of file archived. If a particular implementation does not recognize or permit the specified type, the file will be extracted as if it were a regular file. As this action occurs, `tar` issues a warning to the standard error.

The `atime` and `ctime` fields are used in making incremental backups; they store, respectively, the particular file’s access and status change times.

The `offset` is used by the `--multi-volume` (`-M`) option, when making a multi-volume archive. The offset is number of bytes into the file that we need to restart at to continue the file on the next tape, i.e., where we store the location that a continued file is continued at.

The following fields were added to deal with sparse files. A file is *sparse* if it takes in unallocated blocks which end up being represented as zeros, i.e., no useful data. A test to see if a file is sparse is to look at the number blocks allocated for it versus the number of characters in the file; if there are fewer blocks allocated for the file than would normally be allocated for a file of that size, then the file is sparse. This is the method `tar` uses to detect a sparse file, and once such a file is detected, it is treated differently from non-sparse files.

Sparse files are often `dbm` files, or other database-type files which have data at some points and emptiness in the greater part of the file. Such files can appear to be very large when an ‘`ls -l`’ is done on them, when in truth, there may be a very small amount of important data contained in the file. It is thus undesirable to have `tar` think that it must back up this entire file, as great quantities of room are wasted on empty blocks, which can lead to running out of room on a tape far earlier than is necessary. Thus, sparse files are dealt with so that these empty blocks are not written to the tape. Instead, what is written to the tape is a description, of sorts, of the sparse file: where the holes are, how big the holes are, and how much data is found at the end of the hole. This way, the file takes up potentially far less room on the tape, and when the file is extracted later on, it will look exactly the way it looked beforehand. The following is a description of the fields used to handle a sparse file:

The `sp` is an array of `struct sparse`. Each `struct sparse` contains two 12-character strings which represent an offset into the file and a number of bytes to be written at that offset. The offset is absolute, and not relative to the offset in preceding array element.

The header can hold four of these `struct sparse` at the moment; if more are needed, they are not stored in the header.

The `isextended` flag is set when an `extended_header` is needed to deal with a file. Note that this means that this flag can only be set when dealing with a sparse file, and it is only set in the event that the description of the file will not fit in the allotted room for sparse structures in the header. In other words, an extended_header is needed.

The `extended_header` structure is used for sparse files which need more sparse structures than can fit in the header. The header can fit 4 such structures; if more are needed, the flag `isextended` gets set and the next block is an `extended_header`.

Each `extended_header` structure contains an array of 21 sparse structures, along with a similar `isextended` flag that the header had. There can be an indeterminate number of such `extended_header`s to describe a sparse file.

`REGTYPE`  
`AREGTYPE`  
These flags represent a regular file. In order to be compatible with older versions of `tar`, a `typeflag` value of `AREGTYPE` should be silently recognized as a regular file. New archives should be created using `REGTYPE`. Also, for backward compatibility, `tar` treats a regular file whose name ends with a slash as a directory.

`LNKTYPE`  
This flag represents a file linked to another file, of any type, previously archived. Such files are identified in Unix by each file having the same device and inode number. The linked-to name is specified in the `linkname` field with a trailing null.

`SYMTYPE`  
This represents a symbolic link to another file. The linked-to name is specified in the `linkname` field with a trailing null.

`CHRTYPE`  
`BLKTYPE`  
These represent character special files and block special files respectively. In this case the `devmajor` and `devminor` fields will contain the major and minor device numbers respectively. Operating systems may map the device specifications to their own local specification, or may ignore the entry.

`DIRTYPE`  
This flag specifies a directory or sub-directory. The directory name in the `name` field should end with a slash. On systems where disk allocation is performed on a directory basis, the `size` field will contain the maximum number of bytes (which may be rounded to the nearest disk block allocation unit) which the directory may hold. A `size` field of zero indicates no such limiting. Systems which do not support limiting in this manner should ignore the `size` field.

`FIFOTYPE`  
This specifies a FIFO special file. Note that the archiving of a FIFO file archives the existence of this file and not its contents.

`CONTTYPE`  
This specifies a contiguous file, which is the same as a normal file except that, in operating systems which support it, all its space is allocated contiguously on the disk. Operating systems which do not allow contiguous allocation should silently treat this type as a normal file.

`A` … `Z`  
These are reserved for custom implementations. Some of these are used in the GNU modified format, as described below.

Other values are reserved for specification in future revisions of the P1003 standard, and should not be used by any `tar` program.

The `magic` field indicates that this archive was output in the P1003 archive format. If this field contains `TMAGIC`, the `uname` and `gname` fields will contain the ASCII representation of the owner and group of the file respectively. If found, the user and group IDs are used rather than the values in the `uid` and `gid` fields.

For references, see ISO/IEC 9945-1:1990 or IEEE Std 1003.1-1990, pages 169-173 (section 10.1) for Archive/Interchange File Format; and IEEE Std 1003.2-1992, pages 380-388 (section 4.48) and pages 936-940 (section E.4.48) for pax - Portable archive interchange.

</div>

<!-- source: https://www.gnu.org/software/tar/manual/html_node/Extensions.html -->

<div id="Extensions" class="unnumberedsec">

<span id="GNU-Extensions-to-the-Archive-Format"></span>

### GNU Extensions to the Archive Format

> *(This message will disappear, once this node revised.)*

The GNU format uses additional file types to describe new types of files in an archive. These are listed below.

`GNUTYPE_DUMPDIR`  
`'D'`  
This represents a directory and a list of files created by the `--incremental` (`-G`) option. The `size` field gives the total size of the associated list of files. Each file name is preceded by either a ‘`Y`’ (the file should be in this archive) or an ‘`N`’. (The file is a directory, or is not stored in the archive.) Each file name is terminated by a null. There is an additional null after the last file name.

`GNUTYPE_MULTIVOL`  
`'M'`  
This represents a file continued from another volume of a multi-volume archive created with the `--multi-volume` (`-M`) option. The original type of the file is not given here. The `size` field gives the maximum size of this piece of the file (assuming the volume does not end before the file is written out). The `offset` field gives the offset from the beginning of the file where this part of the file begins. Thus `size` plus `offset` should equal the original size of the file.

`GNUTYPE_SPARSE`  
`'S'`  
This flag indicates that we are dealing with a sparse file. Note that archiving a sparse file requires special operations to find holes in the file, which mark the positions of these holes, along with the number of bytes of data to be found after the hole.

`GNUTYPE_VOLHDR`  
`'V'`  
This file type is used to mark the volume header that was given with the `--label=``archive-label` (`-V ``archive-label`) option when the archive was created. The `name` field contains the `name` given after the `--label=``archive-label` (`-V ``archive-label`) option. The `size` field is zero. Only the first file in each volume of an archive should have this type.

For fields containing numbers or timestamps that are out of range for the basic format, the GNU format uses a base-256 representation instead of an ASCII octal number. If the leading byte is 0xff (255), all the bytes of the field (including the leading byte) are concatenated in big-endian order, with the result being a negative number expressed in two’s complement form. If the leading byte is 0x80 (128), the non-leading bytes of the field are concatenated in big-endian order, with the result being a positive number expressed in binary form. Leading bytes other than 0xff, 0x80 and ASCII octal digits are reserved for future use, as are base-256 representations of values that would be in range for the basic format.

You may have trouble reading a GNU format archive on a non-GNU system if the options `--incremental` (`-G`), `--multi-volume` (`-M`), `--sparse` (`-S`), or `--label=``archive-label` (`-V ``archive-label`) were used when writing the archive. In general, if `tar` does not use the GNU-added fields of the header, other versions of `tar` should be able to read the archive. Otherwise, the `tar` program will give an error, the most likely one being a checksum error.

</div>

<!-- source: https://www.gnu.org/software/tar/manual/html_node/Sparse-Formats.html -->

<div id="Sparse-Formats" class="unnumberedsec">

<span id="Storing-Sparse-Files"></span>

### Storing Sparse Files

<span id="index-sparse-formats"></span> <span id="index-sparse-versions"></span>

The notion of sparse file, and the ways of handling it from the point of view of GNU `tar` user have been described in detail in [Archiving Sparse Files](sparse.html). This chapter describes the internal format GNU `tar` uses to store such files.

The support for sparse files in GNU `tar` has a long history. The earliest version featuring this support that I was able to find was 1.09, released in November, 1990. The format introduced back then is called *old GNU* sparse format and in spite of the fact that its design contained many flaws, it was the only format GNU `tar` supported until version 1.14 (May, 2004), which introduced initial support for sparse archives in PAX archives (see [GNU `tar` and POSIX `tar`](posix.html)). This format was not free from design flaws, either and it was subsequently improved in versions 1.15.2 (November, 2005) and 1.15.92 (June, 2006).

In addition to GNU sparse format, GNU `tar` is able to read and extract sparse files archived by `star`.

The following subsections describe each format in detail.

- <a href="Old-GNU-Format.html" accesskey="1">Old GNU Format</a>
- <a href="PAX-0.html" accesskey="2">PAX Format, Versions 0.0 and 0.1</a>
- <a href="PAX-1.html" accesskey="3">PAX Format, Version 1.0</a>

</div>

<!-- source: https://www.gnu.org/software/tar/manual/html_node/Old-GNU-Format.html -->

<div id="Old-GNU-Format" class="appendixsubsec">

<span id="Old-GNU-Format-1"></span>

#### Old GNU Format

<span id="index-sparse-formats_002c-Old-GNU"></span> <span id="index-Old-GNU-sparse-format"></span>

The format introduced in November 1990 (v. 1.09) was designed on top of standard `ustar` headers in such an unfortunate way that some of its fields overwrote fields required by POSIX.

An old GNU sparse header is designated by type ‘`S`’ (`GNUTYPE_SPARSE`) and has the following layout:

| Offset | Size | Name       | Data type       | Contents                                                          |
|--------|------|------------|-----------------|-------------------------------------------------------------------|
| 0      | 345  |            | N/A             | Not used.                                                         |
| 345    | 12   | atime      | Number          | `atime` of the file.                                              |
| 357    | 12   | ctime      | Number          | `ctime` of the file .                                             |
| 369    | 12   | offset     | Number          | For multivolume archives: the offset of the start of this volume. |
| 381    | 4    |            | N/A             | Not used.                                                         |
| 385    | 1    |            | N/A             | Not used.                                                         |
| 386    | 96   | sp         | `sparse_header` | (4 entries) File map.                                             |
| 482    | 1    | isextended | Bool            | `1` if an extension sparse header follows, `0` otherwise.         |
| 483    | 12   | realsize   | Number          | Real size of the file.                                            |

Each of `sparse_header` object at offset 386 describes a single data chunk. It has the following structure:

| Offset | Size | Data type | Contents                              |
|--------|------|-----------|---------------------------------------|
| 0      | 12   | Number    | Offset of the beginning of the chunk. |
| 12     | 12   | Number    | Size of the chunk.                    |

If the member contains more than four chunks, the `isextended` field of the header has the value `1` and the main header is followed by one or more *extension headers*. Each such header has the following structure:

| Offset | Size | Name       | Data type       | Contents                                                     |
|--------|------|------------|-----------------|--------------------------------------------------------------|
| 0      | 21   | sp         | `sparse_header` | (21 entries) File map.                                       |
| 504    | 1    | isextended | Bool            | `1` if an extension sparse header follows, or `0` otherwise. |

A header with `isextended=0` ends the map.

</div>

<!-- source: https://www.gnu.org/software/tar/manual/html_node/PAX-0.html -->

<div id="PAX-0" class="appendixsubsec">

<span id="PAX-Format_002c-Versions-0_002e0-and-0_002e1"></span>

#### PAX Format, Versions 0.0 and 0.1

<span id="index-sparse-formats_002c-v_002e0_002e0"></span>

There are two formats available in this branch. The version `0.0` is the initial version of sparse format used by `tar` versions 1.14–1.15.1. The sparse file map is kept in extended (`x`) PAX header variables:

<span id="index-GNU_002esparse_002esize_002c-extended-header-variable"></span>

`GNU.sparse.size`

Real size of the stored file;

`GNU.sparse.numblocks` <a href="#index-GNU_002esparse_002enumblocks_002c-extended-header-variable" class="copiable-anchor">¶</a>

Number of blocks in the sparse map;

`GNU.sparse.offset` <a href="#index-GNU_002esparse_002eoffset_002c-extended-header-variable" class="copiable-anchor">¶</a>

Offset of the data block;

`GNU.sparse.numbytes` <a href="#index-GNU_002esparse_002enumbytes_002c-extended-header-variable" class="copiable-anchor">¶</a>

Size of the data block.

The latter two variables repeat for each data block, so the overall structure is like this:

<div class="example">

``` example
GNU.sparse.size=size
GNU.sparse.numblocks=numblocks
repeat numblocks times
  GNU.sparse.offset=offset
  GNU.sparse.numbytes=numbytes
end repeat
```

</div>

This format presented the following two problems:

1.  Whereas the POSIX specification allows a variable to appear multiple times in a header, it requires that only the last occurrence be meaningful. Thus, multiple occurrences of `GNU.sparse.offset` and `GNU.sparse.numbytes` are conflicting with the POSIX specs.
2.  Attempting to extract such archives using a third-party’s `tar` results in extraction of sparse files in *condensed form*. If the `tar` implementation in question does not support POSIX format, it will also extract a file containing extension header attributes. This file can be used to expand the file to its original state. However, posix-aware `tar`s will usually ignore the unknown variables, which makes restoring the file more difficult. See [Extraction of sparse members in v.0.0 format](Sparse-Recovery.html#extracting-sparse-v0x), for the detailed description of how to restore such members using non-GNU `tar`s.

<span id="index-sparse-formats_002c-v_002e0_002e1"></span>

GNU `tar` 1.15.2 introduced sparse format version `0.1`, which attempted to solve these problems. As its predecessor, this format stores sparse map in the extended POSIX header. It retains `GNU.sparse.size` and `GNU.sparse.numblocks` variables, but instead of `GNU.sparse.offset`/`GNU.sparse.numbytes` pairs it uses a single variable:

`GNU.sparse.map` <a href="#index-GNU_002esparse_002emap_002c-extended-header-variable" class="copiable-anchor">¶</a>  
Map of non-null data chunks. It is a string consisting of comma-separated values "`offset`,`size`\[,`offset-1`,`size-1`...\]"

To address the 2nd problem, the `name` field in `ustar` is replaced with a special name, constructed using the following pattern:

<div class="example">

``` example
%d/GNUSparseFile.%p/%f
```

</div>

<span id="index-GNU_002esparse_002ename_002c-extended-header-variable"></span>

The real name of the sparse file is stored in the variable `GNU.sparse.name`. Thus, those `tar` implementations that are not aware of GNU extensions will at least extract the files into separate directories, giving the user a possibility to expand it afterwards. See [Extraction of sparse members in v.0.1 format](Sparse-Recovery.html#extracting-sparse-v0x), for the detailed description of how to restore such members using non-GNU `tar`s.

The resulting `GNU.sparse.map` string can be *very* long. Although POSIX does not impose any limit on the length of a `x` header variable, this possibly can confuse some `tar`s.

</div>

<!-- source: https://www.gnu.org/software/tar/manual/html_node/PAX-1.html -->

<div id="PAX-1" class="appendixsubsec">

<span id="PAX-Format_002c-Version-1_002e0"></span>

#### PAX Format, Version 1.0

<span id="index-sparse-formats_002c-v_002e1_002e0"></span>

The version `1.0` of sparse format was introduced with GNU `tar` 1.15.92. Its main objective was to make the resulting file extractable with little effort even by non-posix aware `tar` implementations. Starting from this version, the extended header preceding a sparse member always contains the following variables that identify the format being used:

`GNU.sparse.major` <a href="#index-GNU_002esparse_002emajor_002c-extended-header-variable" class="copiable-anchor">¶</a>  
Major version

`GNU.sparse.minor` <a href="#index-GNU_002esparse_002eminor_002c-extended-header-variable" class="copiable-anchor">¶</a>  
Minor version

The `name` field in `ustar` header contains a special name, constructed using the following pattern:

<div class="example">

``` example
%d/GNUSparseFile.%p/%f
```

</div>

<span id="index-GNU_002esparse_002ename_002c-extended-header-variable_002c-in-v_002e1_002e0"></span> <span id="index-GNU_002esparse_002erealsize_002c-extended-header-variable"></span>

The real name of the sparse file is stored in the variable `GNU.sparse.name`. The real size of the file is stored in the variable `GNU.sparse.realsize`.

The sparse map itself is stored in the file data block, preceding the actual file data. It consists of a series of decimal numbers delimited by newlines. The map is padded with nulls to the nearest block boundary.

The first number gives the number of entries in the map. Following are map entries, each one consisting of two numbers giving the offset and size of the data block it describes.

The format is designed in such a way that non-posix aware `tar`s and `tar`s not supporting `GNU.sparse.*` keywords will extract each sparse file in its condensed form with the file map prepended and will place it into a separate directory. Then, using a simple program it would be possible to expand the file to its original form even without GNU `tar`. See [Extracting Sparse Members](Sparse-Recovery.html), for the detailed information on how to extract sparse members without GNU `tar`.

</div>

<!-- source: https://www.gnu.org/software/tar/manual/html_node/Formats.html -->

<div id="Formats" class="chapter">

<span id="Controlling-the-Archive-Format"></span>

## 8 Controlling the Archive Format

<span id="index-Tar-archive-formats"></span>

Due to historical reasons, there are several formats of tar archives. All of them are based on the same principles, but have some subtle differences that often make them incompatible with each other.

GNU tar is able to create and handle archives in a variety of formats. The most frequently used formats are (in alphabetical order):

gnu  
Format used by GNU `tar` versions starting with 1.13. This format derived from an early POSIX standard, adding some improvements such as sparse file handling and incremental archives. Unfortunately these features were implemented in a way incompatible with other archive formats.

Archives in ‘`gnu`’ format are able to hold file names of unlimited length. However, file timestamps in this format are integers, so the timestamps have only one-second resolution; any subsecond information is lost. Also, UIDs and GIDs are limited to 64 bits, and device numbers to 63 bits.

oldgnu  
Format used by GNU `tar` of versions prior to 1.12.

v7  
Archive format, compatible with the V7 implementation of tar. This format imposes a number of limitations. The most important of them are:

1.  File names and symbolic links can contain at most 100 bytes.
2.  File sizes must be less than 8 GiB (*2^33* bytes = 8,589,934,592 bytes).
3.  File timestamps must be nonnegative integers less than *2^33* seconds since the Epoch, corresponding to the range from 1970-01-01 00:00:00 (inclusive) to 2242-03-16 12:56:32 (exclusive) UTC, ignoring leap seconds.
4.  It is impossible to store special files (block and character devices, fifos etc.)
5.  UIDs and GIDs must be less than *2^21* (2,097,152).
6.  V7 archives do not contain symbolic ownership information (user and group name of the file owner).

This format has traditionally been used by Automake when producing Makefiles. This practice will change in the future, in the meantime, however this means that projects containing file names more than 100 bytes long will not be able to use GNU `tar` 1.35.90 and Automake prior to 1.9.

ustar  
Archive format defined by POSIX.1-1988 and later. It stores symbolic ownership information. It is also able to store special files. However, it imposes several restrictions as well:

1.  File names can contain at most 255 bytes.
2.  File names longer than 100 bytes must be split at a directory separator in two parts, the first being at most 155 bytes long. So, in most cases file names must be a bit shorter than 255 bytes.
3.  Symbolic links can contain at most 100 bytes.
4.  File sizes must be less than 8 GiB (*2^33* bytes = 8,589,934,592 bytes).
5.  File timestamps must nonnegative integers less than *2^33* seconds since the Epoch, corresponding to the range from 1970-01-01 00:00:00 (inclusive) to 2242-03-16 12:56:32 (exclusive) UTC, ignoring leap seconds.
6.  UIDs, GIDs, device major numbers, and device minor numbers must be less than *2^21* (2,097,152).

star  
The format used by the late Jörg Schilling’s `star` implementation. GNU `tar` can read ‘`star`’ archives but does not produce them.

posix  
The format defined by POSIX.1-2001 and later. This is the most flexible and feature-rich format. It does not impose arbitrary restrictions on file sizes, file timestamp range or resolution, file name lengths, and number of bits in UIDs or device numbers. This format is more recent, so some `tar` implementations cannot handle it properly. However, any `tar` implementation able to read ‘`ustar`’ archives should be able to read most ‘`posix`’ archives as well, except that it will extract any additional information (such as long file names) as extra plain text files and their parent directories.

This archive format will be the default format for future versions of GNU `tar`.

The following table summarizes the limits of each of these formats. “Size” and “Date” stands for file size and date, “Res” for file timestamp resolution (where “1 s” means one second), “Name” for length of file names, “Sym” for length of symbolic links, “Un” for the number of bits in a UID or GID, and “Dn” for the number of bits in a device number. A “-” means the archive format imposes no practical limits, though the operating system may have limits of its own.

| Format | Size     | Date      | Res | Name | Sym | Un  | Dn  |
|--------|----------|-----------|-----|------|-----|-----|-----|
| v7     | \< 8 GiB | 1970–2242 | 1 s | 100  | 100 | 21  | n/a |
| ustar  | \< 8 GiB | 1970–2242 | 1 s | 255  | 100 | 21  | 21  |
| oldgnu | \-       | \-        | 1 s | \-   | \-  | 64  | 63  |
| gnu    | \-       | \-        | 1 s | \-   | \-  | 64  | 63  |
| posix  | \-       | \-        | \-  | \-   | \-  | \-  | \-  |

The default format for GNU `tar` is defined at compilation time. You may check it by running `tar --help`, and examining the last lines of its output. Usually, GNU `tar` is configured to create archives in ‘`gnu`’ format, however, a future version will switch to ‘`posix`’.

- <a href="Compression.html" accesskey="1">Using Less Space through Compression</a>
- <a href="Attributes.html" accesskey="2">Handling File Attributes</a>
- <a href="Portability.html" accesskey="3">Making <code>tar</code> Archives More Portable</a>
- <a href="Reproducibility.html" accesskey="4">Making <code>tar</code> Archives More Reproducible</a>
- <a href="cpio.html" accesskey="5">Comparison of <code>tar</code> and <code>cpio</code></a>

</div>

<!-- source: https://www.gnu.org/software/tar/manual/html_node/Portability.html -->

<div id="Portability" class="section">

<span id="Making-tar-Archives-More-Portable"></span>

### 8.3 Making `tar` Archives More Portable

<span id="index-portable-archives"></span>

Creating a `tar` archive on a particular system that is meant to be useful later on many other machines and with other versions of `tar` is more challenging than you might think. `tar` archive formats have been evolving since the first versions of Unix. Many such formats are around, and are not always compatible with each other. This section discusses a few problems, and gives some advice about making `tar` archives more portable.

One golden rule is simplicity. For example, limit your `tar` archives to contain only regular files and directories, avoiding other kind of special files. Do not attempt to save sparse files or contiguous files as such. Let’s discuss a few more problems, in turn.

- <a href="Portable-Names.html" accesskey="1">Portable Names</a>
- <a href="dereference.html" accesskey="2">Symbolic Links</a>
- <a href="hard-links.html" accesskey="3">Hard Links</a>
- <a href="old.html" accesskey="4">Old V7 Archives</a>
- <a href="ustar.html" accesskey="5">Ustar Archive Format</a>
- <a href="gnu.html" accesskey="6">GNU and old GNU <code>tar</code> format</a>
- <a href="posix.html" accesskey="7">GNU <code>tar</code> and POSIX <code>tar</code></a>
- <a href="Checksumming.html" accesskey="8">Checksumming Problems</a>
- <a href="Large-or-Negative-Values.html" accesskey="9">Large or Negative Values</a>
- [How to Extract GNU-Specific Data Using Other `tar` Implementations](Other-Tars.html)

</div>

<!-- source: https://www.gnu.org/software/tar/manual/html_node/old.html -->

<div id="old" class="subsection">

<span id="Old-V7-Archives"></span>

#### 8.3.4 Old V7 Archives

<span id="index-Format_002c-old-style"></span> <span id="index-Old-style-format"></span> <span id="index-Old-style-archives"></span> <span id="index-v7-archive-format"></span>

Certain old versions of `tar` cannot handle additional information recorded by newer `tar` programs. To create an archive in V7 format (not ANSI), which can be read by these old versions, specify the `--format=v7` option in conjunction with the `--create` (`-c`) (`tar` also accepts `--portability` or `--old-archive` for this option). When you specify it, `tar` leaves out information about directories, pipes, fifos, contiguous files, and device files, and specifies file ownership by group and user IDs instead of group and user names.

When updating an archive, do not use `--format=v7` unless the archive was created using this option.

In most cases, a *new* format archive can be read by an *old* `tar` program without serious trouble, so this option should seldom be needed. On the other hand, most modern `tar`s are able to read old format archives, so it might be safer for you to always use `--format=v7` for your distributions. Notice, however, that ‘`ustar`’ format is a better alternative, as it is free from many of ‘`v7`’’s drawbacks.

</div>

<!-- source: https://www.gnu.org/software/tar/manual/html_node/ustar.html -->

<div id="ustar" class="subsection">

<span id="Ustar-Archive-Format"></span>

#### 8.3.5 Ustar Archive Format

<span id="index-ustar-archive-format"></span>

The archive format defined by the POSIX.1-1988 specification is called `ustar`. Although it is more flexible than the V7 format, it still has many restrictions (see [ustar](Formats.html), for the detailed description of `ustar` format). Along with V7 format, `ustar` format is a good choice for archives intended to be read with other implementations of `tar`.

To create an archive in `ustar` format, use the `--format=ustar` option in conjunction with `--create` (`-c`).

</div>

<!-- source: https://www.gnu.org/software/tar/manual/html_node/gnu.html -->

<div id="gnu" class="subsection">

<span id="GNU-and-old-GNU-tar-format"></span>

#### 8.3.6 GNU and old GNU `tar` format

<span id="index-GNU-archive-format"></span> <span id="index-Old-GNU-archive-format"></span>

GNU `tar` was based on an early draft of the POSIX 1003.1 `ustar` standard. GNU extensions to `tar`, such as the support for file names longer than 100 characters, use portions of the `tar` header record which were specified in that POSIX draft as unused. Subsequent changes in POSIX have allocated the same parts of the header record for other purposes. As a result, GNU `tar` format is incompatible with the current POSIX specification, and with `tar` programs that follow it.

In the majority of cases, `tar` will be configured to create this format by default. This will change in future releases, since we plan to make ‘`POSIX`’ format the default.

To force creation a GNU `tar` archive, use option `--format=gnu`.

</div>

<!-- source: https://www.gnu.org/software/tar/manual/html_node/posix.html -->

<div id="posix" class="subsection">

<span id="GNU-tar-and-POSIX-tar"></span>

#### 8.3.7 GNU `tar` and POSIX `tar`

<span id="index-POSIX-archive-format"></span> <span id="index-PAX-archive-format"></span>

Starting from version 1.14 GNU `tar` features full support for POSIX.1-2001 archives.

A POSIX conformant archive will be created if `tar` was given `--format=posix` (`--format=pax`) option. No special option is required to read and extract from a POSIX archive.

- <a href="PAX-keywords.html" accesskey="1">Controlling Extended Header Keywords</a>

</div>

<!-- source: https://www.gnu.org/software/tar/manual/html_node/PAX-keywords.html -->

<div id="PAX-keywords" class="subsubsection">

<span id="Controlling-Extended-Header-Keywords"></span>

#### 8.3.7.1 Controlling Extended Header Keywords

<span id="index-pax_002doption"></span>

`--pax-option=``keyword-list`

Handle keywords in PAX extended headers. This option is equivalent to `-o` option of the `pax` utility.

`Keyword-list` is a comma-separated list of keyword options, each keyword option taking one of the following forms:

`delete=``pattern`  
When used with one of archive-creation commands, this option instructs `tar` to omit from extended header records that it produces any keywords matching the string `pattern`. If the pattern contains shell metacharacters like ‘`*`’, it should be quoted to prevent the shell from expanding the pattern before `tar` sees it.

When used in extract or list mode, this option instructs tar to ignore any keywords matching the given `pattern` in the extended header records. In both cases, matching is performed using the pattern matching notation described in POSIX 1003.2, 3.13 (see [Wildcards Patterns and Matching](wildcards.html)). For example:

<div class="example">

``` example
--pax-option 'delete=security.*'
```

</div>

would suppress security-related information.

`exthdr.name=``string`  
This keyword allows user control over the name that is written into the ustar header blocks for the extended headers. The name is obtained from `string` after making the following substitutions:

| Meta-character | Replaced By                                                                                                                                   |
|----------------|-----------------------------------------------------------------------------------------------------------------------------------------------|
| %d             | The directory name of the file, equivalent to the result of the `dirname` utility on the translated file name.                                |
| %f             | The name of the file with the directory information stripped, equivalent to the result of the `basename` utility on the translated file name. |
| %p             | The process ID of the `tar` process.                                                                                                          |
| %%             | A ‘`%`’ character.                                                                                                                            |

Any other ‘`%`’ characters in `string` produce undefined results.

If no option ‘`exthdr.name=string`’ is specified, `tar` will use the following default value:

<div class="example">

``` example
%d/PaxHeaders/%f
```

</div>

This default helps make the archive more reproducible. See [Making `tar` Archives More Reproducible](Reproducibility.html). POSIX recommends using ‘`%d/PaxHeaders.%p/%f`’ instead, which means the two archives created with the same set of options and containing the same set of files will be byte-to-byte different. This default will be used if the environment variable `POSIXLY_CORRECT` is set.

`exthdr.mtime=``value`  
This keyword defines the value of the ‘`mtime`’ field that is written into the ustar header blocks for the extended headers. By default, the ‘`mtime`’ field is set to the modification time of the archive member described by that extended header (or to the value of the `--mtime` option, if supplied).

`globexthdr.name=``string`  
This keyword allows user control over the name that is written into the ustar header blocks for global extended header records. The name is obtained from the contents of `string`, after making the following substitutions:

| Meta-character | Replaced By                                                                                                        |
|----------------|--------------------------------------------------------------------------------------------------------------------|
| %n             | An integer that represents the sequence number of the global extended header record in the archive, starting at 1. |
| %p             | The process ID of the `tar` process.                                                                               |
| %%             | A ‘`%`’ character.                                                                                                 |

Any other ‘`%`’ characters in `string` produce undefined results.

If no option ‘`globexthdr.name=string`’ is specified, `tar` will use the following default value:

<div class="example">

``` example
$TMPDIR/GlobalHead.%n
```

</div>

If the environment variable `POSIXLY_CORRECT` is set, the following value is used instead:

<div class="example">

``` example
$TMPDIR/GlobalHead.%p.%n
```

</div>

In both cases, ‘`$TMPDIR`’ stands for the value of the `TMPDIR` environment variable. If `TMPDIR` is not set, `tar` uses ‘`/tmp`’.

`globexthdr.mtime=``value`  
This keyword defines the value of the ‘`mtime`’ field that is written into the ustar header blocks for the global extended headers. By default, the ‘`mtime`’ field is set to the time when `tar` was invoked.

`keyword``=``value`  
When used with one of archive-creation commands, these keyword/value pairs will be included at the beginning of the archive in a global extended header record. When used with one of archive-reading commands, `tar` will behave as if it has encountered these keyword/value pairs at the beginning of the archive in a global extended header record.

`keyword``:=``value`  
When used with one of archive-creation commands, these keyword/value pairs will be included as records at the beginning of an extended header for each file. This is effectively equivalent to `keyword`=`value` form except that it creates no global extended header records.

When used with one of archive-reading commands, `tar` will behave as if these keyword/value pairs were included as records at the end of each extended header; thus, they will override any global or file-specific extended header record keywords of the same names. For example, in the command:

<div class="example">

``` example
tar --format=posix --create \
    --file archive --pax-option gname:=user .
```

</div>

the group name will be forced to a new value for all files stored in the archive.

In any of the forms described above, the `value` may be a string enclosed in curly braces. In that case, the string between the braces is understood either as a textual time representation, as described in [Date input formats](Date-input-formats.html), or a name of the existing file, starting with ‘`/`’ or ‘`.`’. In the latter case, the modification time of that file is used.

For example, to set all modification times to the current date, you use the following option:

<div class="example">

``` example
--pax-option 'mtime:={now}'
```

</div>

<span id="index-archives_002c-binary-equivalent"></span> <span id="index-binary-equivalent-archives_002c-creating"></span>

As another example, the following option helps make the archive more reproducible. See [Making `tar` Archives More Reproducible](Reproducibility.html).

<div class="example">

``` example
--pax-option delete=atime
```

</div>

If you extract files from such an archive and recreate the archive from them, you will also need to eliminate changes due to ctime:

<div class="example">

``` example
--pax-option 'delete=atime,delete=ctime'
```

</div>

Normally `tar` saves an mtime value with subsecond resolution in an extended header for any file with a timestamp that is not on a one-second boundary. This is in addition to the traditional mtime timestamp in the header block. Although you can suppress subsecond timestamp resolution with `--pax-option delete=mtime`, this hack will not work for timestamps before 1970 or after 2242-03-16 12:56:31 <span class="small">UTC</span>.

If the environment variable `POSIXLY_CORRECT` is set, two POSIX archives created using the same options on the same set of files might not be byte-to-byte equivalent even with the above options. This is because the POSIX default for extended header names includes the `tar` process ID, which typically differs at each run. To produce byte-to-byte equivalent archives in this case, either unset `POSIXLY_CORRECT`, or use the following option, which can be combined with the above options:

<div class="example">

``` example
--pax-option exthdr.name=%d/PaxHeaders/%f
```

</div>

</div>

<!-- source: https://www.gnu.org/software/tar/manual/html_node/Checksumming.html -->

<div id="Checksumming" class="subsection">

<span id="Checksumming-Problems"></span>

#### 8.3.8 Checksumming Problems

SunOS and HP-UX `tar` fail to accept archives created using GNU `tar` and containing non-ASCII file names, that is, file names having characters with the eighth bit set, because they use signed checksums, while GNU `tar` uses unsigned checksums while creating archives, as per POSIX standards. On reading, GNU `tar` computes both checksums and accepts either of them. It is somewhat worrying that a lot of people may go around doing backup of their files using faulty (or at least non-standard) software, not learning about it until it’s time to restore their missing files with an incompatible file extractor, or vice versa.

GNU `tar` computes checksums both ways, and accepts either of them on read, so GNU tar can read Sun tapes even with their wrong checksums. GNU `tar` produces the standard checksum, however, raising incompatibilities with Sun. That is to say, GNU `tar` has not been modified to *produce* incorrect archives to be read by buggy `tar`’s. I’ve been told that more recent Sun `tar` now read standard archives, so maybe Sun did a similar patch, after all?

The story seems to be that when Sun first imported `tar` sources on their system, they recompiled it without realizing that the checksums were computed differently, because of a change in the default signing of `char`’s in their compiler. So they started computing checksums wrongly. When they later realized their mistake, they merely decided to stay compatible with it, and with themselves afterwards. Presumably, but I do not really know, HP-UX has chosen their `tar` archives to be compatible with Sun’s. The current standards do not favor Sun `tar` format. In any case, it now falls on the shoulders of SunOS and HP-UX users to get a `tar` able to read the good archives they receive.

</div>

<!-- source: https://www.gnu.org/software/tar/manual/html_node/Large-or-Negative-Values.html -->

<div id="Large-or-Negative-Values" class="subsection">

<span id="Large-or-Negative-Values-1"></span>

#### 8.3.9 Large or Negative Values

<span id="index-large-values"></span> <span id="index-future-time-stamps"></span> <span id="index-negative-time-stamps"></span>

> *(This message will disappear, once this node revised.)*

The above sections suggest to use ‘`oldest possible`’ archive format if in doubt. However, sometimes it is not possible. If you attempt to archive a file whose metadata cannot be represented using required format, GNU `tar` will print error message and ignore such a file. You will than have to switch to a format that is able to handle such values. The format summary table (see [Controlling the Archive Format](Formats.html)) will help you to do so.

In particular, when trying to archive files 8 GiB or larger, or with timestamps not in the range 1970-01-01 00:00:00 through 2242-03-16 12:56:31 <span class="small">UTC</span>, you will have to chose between GNU and POSIX archive formats. When considering which format to choose, bear in mind that the GNU format uses two’s-complement base-256 notation to store values that do not fit into standard ustar range. Such archives can generally be read only by a GNU `tar` implementation. Moreover, they sometimes cannot be correctly restored on another hosts even by GNU `tar`. For example, using two’s complement representation for negative time stamps that assumes a signed 32-bit `time_t` generates archives that are not portable to hosts with differing `time_t` representations.

On the other hand, POSIX archives, generally speaking, can be extracted by any tar implementation that understands older ustar format. The exceptions are files 8 GiB or larger, or files dated before 1970-01-01 00:00:00 or after 2242-03-16 12:56:31 <span class="small">UTC</span>

</div>

<!-- source: https://www.gnu.org/software/tar/manual/html_node/Other-Tars.html -->

<div id="Other-Tars" class="subsection">

<span id="How-to-Extract-GNU_002dSpecific-Data-Using-Other-tar-Implementations"></span>

#### 8.3.10 How to Extract GNU-Specific Data Using Other `tar` Implementations

In previous sections you became acquainted with various quirks necessary to make your archives portable. Sometimes you may need to extract archives containing GNU-specific members using some third-party `tar` implementation or an older version of GNU `tar`. Of course your best bet is to have GNU `tar` installed, but if it is for some reason impossible, this section will explain how to cope without it.

When we speak about *GNU-specific* members we mean two classes of them: members split between the volumes of a multi-volume archive and sparse members. You will be able to always recover such members if the archive is in PAX format. In addition split members can be recovered from archives in old GNU format. The following subsections describe the required procedures in detail.

- <a href="Split-Recovery.html" accesskey="1">Extracting Members Split Between Volumes</a>
- <a href="Sparse-Recovery.html" accesskey="2">Extracting Sparse Members</a>

</div>
