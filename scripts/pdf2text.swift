import Foundation
import PDFKit

// pdf2text <in.pdf> <out.txt>: the text of every page, pages separated by a
// form feed, as PDFKit extracts it.
let args = CommandLine.arguments
guard args.count == 3, let doc = PDFDocument(url: URL(fileURLWithPath: args[1])) else {
    FileHandle.standardError.write("usage: pdf2text in.pdf out.txt\n".data(using: .utf8)!)
    exit(2)
}
var out = ""
for i in 0..<doc.pageCount {
    out += doc.page(at: i)?.string ?? ""
    out += "\n\u{0C}\n"
}
try out.write(toFile: args[2], atomically: true, encoding: .utf8)
print("pages \(doc.pageCount)")
