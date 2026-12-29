# Quick reference
## Quick reference
> annual report :: names with both words, in any order
> jpg|png :: either word
> report !draft :: "report" without "draft"
> "annual report" :: exactly this phrase
> *.pdf :: names ending in .pdf
> ext:pdf;docx :: these file types
> photo:  video:  audio:  doc: :: all files of that kind
> folder:photos :: only folders
[windows] > in:"C:\Photos" ext:jpg :: JPGs anywhere below that folder
[linux] > in:"/home/anna/Photos" ext:jpg :: JPGs anywhere below that folder
> photo: path:holi :: photos with "holi" in their folder's name or their own
> photo: path:summer path:holi :: the same with several words, in any order
> size:>10mb :: larger than 10 MB
> dm:today  dm:7days :: changed today, or in the last 7 days
> content:invoice :: "invoice" inside files, not in names
> doctext:invoice  ocrtext:invoice :: only in documents, or only in text read by OCR
> case:README :: capitals exactly as typed
