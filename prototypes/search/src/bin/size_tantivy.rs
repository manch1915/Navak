//! Executable-size probe: baseline plus a tantivy index with the Russian stemmer.

use std::io::BufRead;

use tantivy::collector::TopDocs;
use tantivy::query::QueryParser;
use tantivy::schema::{IndexRecordOption, STRING, Schema, TextFieldIndexing, TextOptions};
use tantivy::tokenizer::{
    Language, LowerCaser, SimpleTokenizer, Stemmer, StopWordFilter, TextAnalyzer,
};
use tantivy::{Index, TantivyDocument, doc};

fn main() -> tantivy::Result<()> {
    let mut sb = Schema::builder();
    let opts = TextOptions::default().set_indexing_options(
        TextFieldIndexing::default()
            .set_tokenizer("ru")
            .set_index_option(IndexRecordOption::WithFreqsAndPositions),
    );
    let text = sb.add_text_field("text", opts);
    let project = sb.add_text_field("project", STRING);
    let index = Index::create_in_ram(sb.build());
    let mut analyzer = TextAnalyzer::builder(SimpleTokenizer::default())
        .filter(LowerCaser)
        .dynamic();
    if let Some(stop) = StopWordFilter::new(Language::Russian) {
        analyzer = analyzer.filter_dynamic(stop);
    }
    index.tokenizers().register(
        "ru",
        analyzer
            .filter_dynamic(Stemmer::new(Language::Russian))
            .build(),
    );
    let mut writer = index.writer::<TantivyDocument>(15_000_000)?;
    let stdin = std::io::stdin();
    for line in stdin.lock().lines().map_while(Result::ok) {
        writer.add_document(doc!(text => line, project => "p"))?;
    }
    writer.commit()?;
    let reader = index.reader()?;
    let parser = QueryParser::for_index(&index, vec![text]);
    let q = parser.parse_query("ошибка")?;
    let hits = reader
        .searcher()
        .search(&q, &TopDocs::with_limit(10).order_by_score())?;
    println!("{}", hits.len());
    Ok(())
}
