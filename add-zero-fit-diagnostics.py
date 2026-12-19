#!/usr/bin/env python3
import argparse
from pathlib import Path

parser = argparse.ArgumentParser()
parser.add_argument("zero_source", type=Path)
args = parser.parse_args()

page = args.zero_source / "src/sm/btree_page_h.cpp"
split = args.zero_source / "src/sm/btree_impl_split.cpp"
page_text = page.read_text()
split_text = split.read_text()

if "ZERO_NODE_FIT" in page_text and "ZERO_POST_SPLIT_FIT" in split_text:
    print("诊断补丁已安装")
    raise SystemExit(0)
if "ZERO_NODE_FIT" in page_text or "ZERO_POST_SPLIT_FIT" in split_text:
    raise SystemExit("检测到部分补丁已安装，源码未修改")

needle = "    if (!page()->insert_item(slot+1, false, poormkey, child, v)) {"
if page_text.count(needle) != 1:
    raise SystemExit("找不到预期的父页插入位置，源码未修改")

start = split_text.find("rc_t btree_impl::_sx_split_if_needed")
end = split_text.find("rc_t btree_impl::_sx_adopt_foster_all", start + 1)
if start < 0 or end < 0:
    raise SystemExit("找不到预期的分裂函数，源码未修改")

function = split_text[start:end]
tail = "    return RCOK;\n}"
if function.count(tail) != 1:
    raise SystemExit("分裂函数的返回位置与预期不同，源码未修改")

page_text = page_text.replace(needle, r'''    const auto fit_available = usable_space();
    if (!page()->insert_item(slot+1, false, poormkey, child, v)) {
        std::fprintf(stderr,
            "ZERO_NODE_FIT parent=%llu slot=%d available=%zu payload=%zu needed=%zu "
            "key_len=%zu prefix=%zu precheck=%d\n",
            static_cast<unsigned long long>(pid()), static_cast<int>(slot),
            static_cast<size_t>(fit_available), static_cast<size_t>(v.size()),
            static_cast<size_t>(page()->predict_item_space(v.size())),
            static_cast<size_t>(klen), static_cast<size_t>(prefix_length),
            static_cast<int>(check_space_for_insert_node(key)));''')

function = function.replace(tail, r'''    if (!page.check_space_for_insert_node(new_key)) {
        std::fprintf(stderr,
            "ZERO_POST_SPLIT_FIT target=%llu new_foster=%llu key_len=%zu\n",
            static_cast<unsigned long long>(page.pid()),
            static_cast<unsigned long long>(new_page_id),
            static_cast<size_t>(new_key.get_length_as_keystr()));
    }
    return RCOK;
}''')

page.write_text("#include <cstdio>\n" + page_text)
split.write_text("#include <cstdio>\n" + split_text[:start] + function + split_text[end:])
print("诊断补丁已安装")
