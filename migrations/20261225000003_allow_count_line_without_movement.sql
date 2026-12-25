-- A count that a till sends late keeps the difference it found, but moves no stock of an item that
-- was counted again since (docs/contract/stock.md, "Records that waited"). So a line with a
-- difference no longer always names a movement. A line with none still never does.
alter table stock_count_line
    drop constraint stock_count_line_movement_id_check,
    add constraint stock_count_line_movement_id_check
        check (difference_milli <> 0 or movement_id is null);
