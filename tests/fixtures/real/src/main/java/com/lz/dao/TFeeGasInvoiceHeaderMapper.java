package com.lz.dao;

import java.util.List;
import org.apache.ibatis.annotations.Param;

/**
 * 燃气发票抬头。
 */
public interface TFeeGasInvoiceHeaderMapper {

    /**
     * 按主键查询。
     *
     * @param companyId 公司标识
     * @param invoiceId 发票标识
     * @return 发票抬头
     */
    TFeeGasInvoiceHeader selectById(@Param("companyId") String companyId,
                                   @Param("invoiceId") String invoiceId);

    /**
     * 按公司查询全部抬头。
     */
    List<TFeeGasInvoiceHeader> selectByCompany(@Param("companyId") String companyId);

    /**
     * 新增。
     */
    int insertHeader(TFeeGasInvoiceHeader record);

    int updateHeader(TFeeGasInvoiceHeader record);
}
